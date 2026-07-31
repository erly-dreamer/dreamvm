# erly-cluster-blocking

Status: ready
Release: v0.1
Layer: 7 (depends on `erly-cluster`, `erly-erldist-blocking`,
`erly-erldist`, `erly-rpc`, `erly-etf`, `erly-symbols`, plus the
codec siblings already depended on by `erly-cluster`)
Peer-OTP: inherits from `erly-cluster`

## What this crate is

The blocking client half of an ADR-0017-style sans-io / -blocking pair for the
BEAM-cluster introspection toolkit. Pairs with `erly-cluster`
(the sans-io aggregator at layer 6, which itself composes codec siblings
per ADR 0017); this crate owns the connection-driving wrapper:

- `ClusterClient<A: Adapter = DistConnection>` -- a connection-owning
  client generic over the `erly-erldist::Adapter` trait.
- `ClusterClient::connect(local, peer, cookie, options)` -- performs the
  EPMD lookup + dist handshake + local-caller synthesis, returning a
  ready-to-use client. Standalone constructor per ADR 0022;
  fabricates a `self_pid`.
- **Node-bound construction** lives on the host crate as
  [`Node::start_cluster_blocking`](erly-node-blocking.md), per ADR 0025. The
  Node-bound entry point belongs on the Node crate, not on
  `ClusterClient`: it borrows a real local pid from the Node's
  `ProcessRegistry` and wires this client to the Node-owned adapter,
  returning `(ClusterClient, Pid)` so the caller can `recv` on the
  mailbox. See Out of scope.
- `ClusterClient::probe()` -- a zero-side-effect liveness check
  (`erlang:node/0`), matching the convention adopted across the
  `-blocking` family. Used as the sentinel for
  `erly_otp_harness::OtpFixture::connect_live_with_retry`.
- One typed method per `erly-cluster::Session` verb, with the same
  signature minus the `timeout: Duration` arg (carried internally) and
  with the borrow lifetime gone. The full set mirrors `Session`:
  `process_list`, `process_info`, `registered`, `whereis`, `is_alive`,
  `which_applications`, `loaded_applications`, `supervision_tree`,
  `application_master`, `application_master_child`, `count_children`,
  `code_all_loaded`, `code_module_status_all`, `code_which`,
  `ets_all`, `ets_info`, `ets_fixed`, `ets_fixation`, `ets_first_keys`,
  `system_info_one`, `system_info`, `memory`, `statistics`,
  `schedulers_online`, `system_flag`,
  `nodes`, `nodes_connected`, `nodes_filtered`,
  `net_kernel_state`, `peer_node_name`, `net_ticktime`,
  `globally_registered_names`, `whereis_globally`.
  `ets_info` returns `Option<EtsInfo>`: `None` is OTP's `undefined` reply for
  a table that no longer exists, while `Some(info)` is metadata for a present
  table.
- `ClusterClientError` -- the blocking error type, wrapping the sans-io
  `SessionError` via `From` plus adding the standard blocking-only
  variants (`Connect`, `Adapter`, `ZeroCreation`, `RpcTimeout`, `NodeDown`).

Per ADR 0017, the sans-io codec / aggregator is `erly-cluster`. Tool
builders that want only the encoders + decoders + borrow-based
`Session` without the I/O stack compose against that crate directly.

This crate is the blocking client half of the `erly-cluster` capability
triplet (ADR 0029). The sans-io codec is `erly-cluster`; the tokio sibling
is `erly-cluster-tokio` (Wave 4 work). All three share the same wire shape
and method names.

See `docs/stewardship/capability-family-shape.md` for the cross-crate shape
conventions (entry points, BadRpc lifting, group-leader handling, test strategy).

## Why this exists

Two caller profiles, one seam (per ADR 0017's "split when the seam is
load-bearing"):

- The borrow-based `erly-cluster::Session<'a, A>` (sans-io) fits
  callers that multiplex non-RPC work over the same dist channel and
  keep ownership of `(DistConnection, Rpc)`.
- The owning `ClusterClient` (this crate) fits the common case where a
  tool just wants a typed connection to a cluster: it owns the adapter
  and the `Rpc` across the connection lifetime, exposes
  `probe_companion` / `drive_codec` as instance methods, and removes
  the `(conn, rpc, session)` boilerplate at every call site.

## Scope

`ClusterClient` is a thin owning wrapper over `Session`. Each method
constructs a local `Session` over its `&mut self` borrows of `adapter`
+ `rpc`, delegates, and returns the result. No new RPC verbs are
introduced -- the sans-io `Session` remains canonical. The client timeout
is a per-RPC round-trip deadline. Methods that intentionally compose
several OTP calls, such as `system_info(&[...])`, can wait up to one
deadline per underlying call.

### Public surface

```text
pub struct ClusterClient<A: Adapter = DistConnection> {
    adapter: A,
    rpc: Rpc,
    peer_info: PeerInfo,
    timeout: Duration,  // default per-RPC timeout
}

impl ClusterClient<DistConnection> {
    pub fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, ClusterClientError>;
}

impl<A: Adapter> ClusterClient<A> {
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self;
    pub fn peer(&self) -> &PeerInfo;
    pub fn close(self);

    /// Override the default per-RPC timeout. Initial default: 5s
    /// (matches `Session`'s common pattern). Multi-RPC methods such as
    /// `system_info(&[...])` apply it once per underlying round trip.
    pub fn set_timeout(&mut self, timeout: Duration);

    /// Zero-side-effect liveness probe (`erlang:node/0`). Useful as
    /// the sentinel for OtpFixture::connect_live_with_retry.
    pub fn probe(&mut self) -> Result<Atom, ClusterClientError>;

    // One method per Session verb. Each delegates internally:
    pub fn process_list(&mut self) -> Result<Vec<Pid>, ClusterClientError>;
    pub fn process_info(
        &mut self,
        pid: Pid,
        keys: process::ProcessInfoKeys,
    ) -> Result<Option<process::ProcessInfo>, ClusterClientError>;
    // ... (full set per the Session surface) ...
    pub fn application_master_child(
        &mut self,
        master: Pid,
    ) -> Result<Option<Pid>, ClusterClientError>;
    pub fn count_children(
        &mut self,
        root: app::SupervisorRef,
    ) -> Result<app::ChildCounts, ClusterClientError>;
    pub fn code_all_loaded(&mut self) -> Result<Vec<code::ModuleEntry>, ClusterClientError>;
    pub fn code_module_status_all(
        &mut self,
    ) -> Result<Vec<(Atom, code::ModuleStatus)>, ClusterClientError>;
    pub fn code_which(
        &mut self,
        module: Atom,
    ) -> Result<Option<code::ModuleSource>, ClusterClientError>;
    pub fn ets_first_keys(
        &mut self,
        table: ets::EtsTableId,
        max: usize,
    ) -> Result<Vec<Term>, ClusterClientError>;
    pub fn system_flag(
        &mut self,
        flag: system::SystemFlag,
    ) -> Result<system::SystemFlagPrevious, ClusterClientError>;
    pub fn net_kernel_state(&mut self) -> Result<erly_net_kernel::DistState, ClusterClientError>;
    // ... etc ...
}
```

`connect` derives `peer_info` from the authenticated `DistConnection`
handshake. `with_adapter` is the generic injection point for a
caller-supplied authenticated `(adapter, rpc, peer_info)` triple; the
`Adapter` trait does not expose peer identity, so generic construction
cannot validate `peer_info` independently.

### Error type

```text
pub enum ClusterClientError {
    Connect(erly_erldist_blocking::DistBlockingError),
    Cluster {
        call: &'static str,
        source: SessionError<erly_erldist_blocking::DistBlockingError>,
    },
    Adapter {
        call: &'static str,
        source: Box<dyn std::error::Error + Send + Sync + 'static>,
    },
    ZeroCreation(erly_rpc::ZeroCreation),
    RpcTimeout { call: &'static str },
    NodeDown { call: &'static str, reason: Option<NodeDownReason> },
}
```

`Session::drive`'s `BadRpc(Term)`, `BadReply { reason }`, and
`Cluster` failures flow through `Cluster { call, source }`. The
typed `SessionError` remains intact while `call` identifies the
`ClusterClient` method that initiated the operation. The
explicit `Adapter` arm exists for parity with other `-blocking` crates
even though `Session` already wraps adapter errors via
`SessionError::Adapter`; it retains both the originating method name and
the typed source. `ZeroCreation` is returned by `connect` when
the caller-supplied `HandshakeIdentity` has `creation == 0`; the check
runs before the network attempt so no live peer is required to trigger
it. `NodeDown` carries the OTP-`nodedown_reason`-faithful coarse cause
from `DistEvent::Closed` (ADR 0026), or `None` if no `Closed` was
observed in the same poll batch.

## Out of scope

### Out of domain

- **Mutation operations.** Inherited from `erly-cluster`. The sans-io
  mutation surface lives in the ready sibling `erly-cluster-mutate`; a
  `ClusterClient`-shaped blocking client for mutation (`erly-cluster-mutate-blocking`)
  follows that codec when the tokio/blocking capability sweep reaches it.
  `system_flag` stays in scope here (inherited from `erly-cluster`, which
  delegates it to the `erly-system-info` codec sibling).
- **Multi-node fan-out.** `erly-cluster-fanout` handles N-peer composition.
  `ClusterClient` is single-peer; callers wanting fan-out use
  `erly-dist-pool-blocking` + `erly-cluster-fanout` over `ClusterClient`-shaped
  composition.
- **Trace streaming.** `erly-trace-blocking` owns trace event subscription;
  not in scope here.
- **Salsa / incremental layers.** `erly-cluster-salsa` would compose
  over `ClusterClient` (or `Session`) when it lands.
- **`Node::start_cluster_blocking` constructor.** Per ADR 0025, the
  Node-bound entry point lives on `erly-node-blocking`, not on
  `ClusterClient`. The Node owns the adapter and `ProcessRegistry`;
  the constructor borrows a real local pid from the Node and wires
  the client to the Node-owned adapter. This is a permanent
  ownership cut, not a deferral: the entry point never moves to
  this crate.
- **Tokio runtime.** This crate is blocking-only by design (ADR 0028).
  The tokio sibling is `erly-cluster-tokio`.

### Deferred (with engineering reason)

- **Per-call timeout overrides.** Speculative ergonomics, not a
  domain gap: v0.1 carries a single client-wide default plus the
  explicit `set_timeout` mutator, so a caller can already vary the
  budget per call by setting the timeout before the call and
  resetting after. Per-call overrides on each method
  (`process_list_with_timeout(...)`) are mechanical but double the
  method count; a caller pattern justifying the surface earns it.

## Definition of done for v0.1

- `ClusterClient::connect`, `with_adapter`, `peer`, `close`, `probe`,
  `set_timeout` implemented per the surface above.
- One typed method per `erly-cluster::Session` verb, spanning process
  / app / code / ets / system / net_kernel / global domains. Each
  delegates by constructing a local `Session` over `&mut self`'s
  adapter + rpc borrows.
- `ClusterClientError` with `From<DistBlockingError>` (for `Connect`)
  and `From<ZeroCreation>`, the `Cluster { call, source }` variant
  populated via the public `map_session_error` helper (no blanket
  `From`, so `RpcTimeout` / `NodeDown` / `Adapter` can be lifted to
  top-level variants), and the blocking-only `RpcTimeout` / `NodeDown`
  variants. `NodeDown` carries `reason: Option<NodeDownReason>` per
  ADR 0026.
- No `unsafe`, no `panic!` on user input, no `unwrap` outside tests.
- Real-OTP integration test at
  `crates/erly-cluster-blocking/tests/realotp.rs`: not `#[ignore]`-gated
  (per the live-tests-run-by-default discipline). Spins up `epmd` +
  an OTP node via `OtpFixture`, uses
  `OtpFixture::connect_live_with_retry` with `ClusterClient::probe` as
  sentinel, exercises every v0.1 method against the live peer. This
  validates the I/O-tier path at the *wrapper* entry point;
  `erly-cluster::tests::realotp` keeps its own realotp suite, which
  exercises `Session` over a *raw* `(DistConnection, Rpc)` -- a distinct
  entry point, so the two are complementary defense-in-depth rather than
  duplicates. In particular `erly-cluster`'s
  `ets_first_keys_against_real_otp_with_companion` (the companion-loaded
  happy path) stays there and this crate's realotp defers to it for that
  case (the companion-load `code:load_binary/3` machinery lives at the
  raw-session layer).
- Mock-adapter unit tests covering the lifecycle (init, drive,
  close), the error-mapping `From` impls, the `probe` round trip,
  and `RpcTimeout` / `NodeDown` paths via
  `erly_otp_harness::mock::MockAdapter`.
- Layer 7 entry in `crates/xtask/src/main.rs::layer_map`.
- Scope-doc Status flipped to `ready` (Release: v0.1) and the
  per-crate at-a-glance row in `02-roadmap.md` updated.

## Performance budget

Per-call overhead dominated by the RPC round trip. The wrapper's own
work -- `Session::new` over `&mut self` borrows, delegating, mapping
the error variants -- is microseconds. Cold path; no benchmark
earned.

## Test strategy

- **No oracle file.** Per ADR 0016 (adapter-crate carve-out),
  wire-format oracles live one layer down in `erly-erldist`;
  this wrapper adds no new wire interpretation. The real-OTP
  integration test is the live differential.
- **Unit tests** for the error-mapping `From` impls and the lifecycle
  invariants.
- **Mock-adapter tests** (`tests/lifecycle.rs`) confirm call
  sequencing for each method via `MockAdapter`. Mirrors the
  established `-blocking` lifecycle pattern.
- **Real-OTP integration test** (`tests/realotp.rs`) exercises every
  v0.1 method against a live peer. Live-by-default per
  `docs/stewardship/test-discipline.md`; uses
  `OtpFixture::connect_live_with_retry` with `ClusterClient::probe` as
  the sentinel.

## Runtime stance

Std-only plus the deps named in the Layer header. No tokio /
async-std (per ADR 0002 for the sans-io tier; this -blocking crate is the
blocking-adapter shape).

## Open questions

1. **Should `process_info` return `Result<Option<ProcessInfo>>` or
   surface the "process exited" case as a distinct error variant?**
   `Session::process_info` returns `Option<ProcessInfo>` today. The
   blocking wrapper inherits this. Revisit if a caller pattern surfaces
   that benefits from the distinct error.

2. **Should `supervision_tree` walk recursively in `ClusterClient`?**
   `Session::supervision_tree` walks one level. The recursive walk
   lives in `Session` per the cluster scope doc's Open Question 3.
   Lands here once it lands there.

3. **Composition with `erly-cluster-fanout`.** The fanout crate
   composes over the sans-io `Session` today; whether it should grow
   a `ClusterClient`-shaped variant is its own scope question. Likely
   yes, but the surface lives in that crate, not here.

## Notes on design choices

- **Owns adapter + rpc internally.** Matches every other `-blocking`
  crate. Callers that want to multiplex over the same channel
  continue to use the sans-io `Session` directly.
- **One method per Session verb, no new verbs.** The sans-io aggregator
  is the canonical surface for verbs; this crate is purely an
  ownership / ergonomics shift. New verbs always go to
  `erly-cluster` first.
- **Re-export of typed shapes.** Like every other `-blocking`, this crate
  `pub use`s the relevant types from `erly-cluster` so callers
  don't need a second dep for the typed reply shapes. The same applies
  to the connection and identity vocabulary the client hands back:
  `Adapter`, `DFlags`, `HandshakeIdentity`, `HandshakeRole`,
  `NodeDownReason` and `PeerInfo` from `erly-erldist`; `ConnectOptions`,
  `DistBlockingError` and `DistConnection` from `erly-erldist-blocking`;
  `Rpc` and `ZeroCreation` from `erly-rpc`; `Atom`, `NodeName` and `Pid`
  from `erly-symbols`; `Term` from `erly-etf`.
- **`probe()` as a first-class method, not a hidden helper.** Matches
  the `TraceClient::probe` pattern. Useful both for the realotp test
  helper and for production callers that need a liveness check.

## Cross-references

- ADR 0017 -- sans-io / -live split pattern.
- ADR 0022 -- identity sources (standalone vs Node-bound
  constructors).
- ADR 0029 -- capability triplet naming convention.
- `docs/crates/erly-cluster.md` -- the sans-io aggregator this
  crate wraps.
- `docs/crates/erly-cluster-fanout.md` -- multi-peer composition.
- `docs/stewardship/capability-family-shape.md` -- cross-crate shape
  conventions.
- `docs/stewardship/test-discipline.md` -- live-tests-by-default and
  the `connect_live_with_retry` sentinel pattern.
