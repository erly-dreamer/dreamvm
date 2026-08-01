# erly-system-info-tokio

Status: ready
Release: v0.1
Layer: 5 (depends on `erly-system-info`, `erly-symbols`, `erly-etf`,
`erly-rpc`, `erly-rpc-tokio`, `erly-erldist`, `erly-erldist-tokio`)
Peer-OTP: 26.0+ (inherits from `erly-system-info`)

## What this crate is

The async tokio client of the `erly-system-info` capability per
ADR 0029 (which broadened ADR 0017's sans-io / -blocking split:
every capability ships as a sans-io codec, a `-blocking` client,
and a `-tokio` client). Wraps the OTP `erlang:system_info/1`,
`erlang:statistics/1`, `erlang:memory/0,1`, `erlang:nodes/0,1,2`,
and `erlang:system_flag/2` BIF surface. The async counterpart of
`erly-system-info-blocking`; pairs with `erly-system-info`
(the sans-io codec, layer 4). This crate owns the async
connection-driving wrapper:

- `SystemInfoTokioClient<A: AsyncAdapter>` -- a connection-owning async
  client generic over the `erly_erldist::AsyncAdapter` trait.
- `SystemInfoTokioClient::connect(local, peer, cookie, options).await` --
  performs the EPMD lookup + dist handshake + local-caller synthesis,
  returning a ready-to-use client. Spawns an inner `AsyncClient` driver task.
- `SystemInfoTokioClient::with_adapter(adapter, rpc, peer_info)` -- ADR-0024
  constructor for sharing an adapter across BIF families or wiring a
  non-default transport (TLS, bespoke); also backs `MockAsyncAdapter`
  unit tests.
- Async method wrappers for: `system_info`, `system_info_many`, `statistics`,
  `memory`, `memory_one`, `nodes`, `nodes_filtered`, `nodes_with_info`,
  `system_flag`, and `schedulers_online` convenience wrapper.
- `SystemInfoTokioClientError` -- the async error type, mirroring the blocking
  sibling's variants with `DistTokioError` in place of `DistBlockingError`
  and `DriverGone` added for async driver-task failure. Implements
  `From<DriveError<A::Error>>` so `AsyncClient` can propagate drive-loop
  errors without knowing the concrete error type.

Per ADR 0017, the sans-io codec is `erly-system-info`. Tool builders that
want only the encoders / decoders without the I/O stack compose against that
crate directly. The blocking alternative is `erly-system-info-blocking`.

Reference: `erts/preloaded/src/erlang.erl`.

## In scope

```text
/// Generic over adapter; default is erly_erldist_tokio::DistConnection.
pub struct SystemInfoTokioClient<A: AsyncAdapter + Send + 'static> { ... }

impl SystemInfoTokioClient<erly_erldist_tokio::DistConnection> {
    // Standalone constructor per ADR 0022 (fabricated self_pid).
    pub async fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, SystemInfoTokioClientError>;
}

impl<A: AsyncAdapter + Send + 'static> SystemInfoTokioClient<A> {
    /// ADR-0024 constructor: adapter sharing / non-default transport;
    /// also backs `MockAsyncAdapter` tests.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self;

    // Per-client RPC timeout (default 5 s). Applies to every BIF method.
    pub fn rpc_timeout(&self) -> Duration;
    pub fn set_rpc_timeout(&mut self, timeout: Duration);

    pub fn peer(&self) -> &PeerInfo;
    pub async fn close(self);

    pub async fn system_info(&self, key: SystemInfoKey)
        -> Result<SystemInfoValue, SystemInfoTokioClientError>;
    pub async fn system_info_many(&self, keys: &[SystemInfoKey])
        -> Result<SystemInfo, SystemInfoTokioClientError>;
    pub async fn statistics(&self, key: StatisticsKey)
        -> Result<StatisticsValue, SystemInfoTokioClientError>;
    pub async fn memory(&self) -> Result<MemorySnapshot, SystemInfoTokioClientError>;
    pub async fn memory_one(&self, ty: MemoryType)
        -> Result<u64, SystemInfoTokioClientError>;
    pub async fn nodes(&self) -> Result<Vec<NodeName>, SystemInfoTokioClientError>;
    pub async fn nodes_filtered(&self, filter: NodeFilter)
        -> Result<Vec<NodeName>, SystemInfoTokioClientError>;
    pub async fn nodes_with_info(&self, filter: NodeFilter, opts: NodesInfoOptions)
        -> Result<Vec<NodeInfo>, SystemInfoTokioClientError>;
    pub async fn system_flag(&self, flag: SystemFlag)
        -> Result<SystemFlagPrevious, SystemInfoTokioClientError>;
    pub async fn schedulers_online(&self) -> Result<u32, SystemInfoTokioClientError>;
}

// ----- error type ----------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum SystemInfoTokioClientError {
    Connect(DistTokioError),
    Adapter(Box<dyn StdError + Send + Sync>),
    BadRpc { call: &'static str, reason: Box<Term> },
    UnexpectedReply { call: &'static str, term: Box<Term> },
    DecodeKey { call: &'static str, key: ErrorKey, got: TermDescription },
    FlagValueOverflow { flag: &'static str, value: u32 },
    NestedMultiFilter,
    SpawnNotNegotiated(SpawnNotNegotiated),
    RpcTimeout { call: &'static str },
    NodeDown { call: &'static str, reason: ClosedReason },
    ZeroCreation(ZeroCreation),
    DriverGone { call: &'static str },   // async-tier only: driver task exited unexpectedly
}
```

`DriverGone` is the async-only variant not present on the blocking sibling.
`DriverGone` means the async driver task died (panic / shutdown);
`SpawnNotNegotiated` means an erpc entry point was invoked against an
`Rpc` built with `spawn_negotiated = false` -- distinct faults, no
longer collapsed into one variant. The `NodeDown` variant carries a
typed `ClosedReason` from the dist drive loop (the blocking sibling's
`NodeDown` has only the `call` field; the async drive loop captures the
close reason). `From<SystemInfoError>`
flattens the five codec-side error variants
(`BadRpc`, `UnexpectedReply`, `DecodeKey`, `FlagValueOverflow`,
`NestedMultiFilter`) into the matching async variants.

Re-exports from `erly-system-info`: all typed shapes and codec-public types
(`SystemInfoKey`, `SystemInfoValue`, `SystemInfo`, `StatisticsKey`,
`StatisticsValue`, `MemoryType`, `MemorySnapshot`, `NodeFilter`, `NodeInfo`,
`NodesInfoOptions`, `SequentialTracer`, `Snif`, `MaxHeapSize`,
`MaxHeapSizeOptions`, `MaxHeapSizeSettings`, `SystemFlag`,
`SystemFlagPrevious`, `TimeOffset`, `SystemInfoError`,
`ErrorKey`, `TermDescription`, `CpuTopologyVariant`, `DynamicTrace`,
`MultiSchedulingStatus`, `SystemLogger`, and the remaining value and
option types).
Re-exports from `erly-erldist`: `AsyncAdapter`, `DFlags`, `HandshakeIdentity`,
`HandshakeRole`, `PeerInfo`; `ConnectOptions` from `erly-erldist-tokio`;
`ClosedReason` and `ShutdownResult` from `erly-rpc-tokio`; `SpawnNotNegotiated`
from `erly-rpc` so callers of `close()` / `NodeDown { reason, .. }` /
`SpawnNotNegotiated(_)` can name the types without a direct `erly-rpc-tokio`
/ `erly-rpc` dep.

### Re-exports

Every workspace type this crate's public surface hands a caller is
nameable from the crate root -- including the types reachable one
step further in, as a public field or variant payload of a type the
client itself hands over -- so nobody needs a second dependency to
spell something they were given (`cargo xtask check-reexports`
enforces the first step of that; the second is reviewed).

- The `erly-system-info` codec surface, including the four types that
  are reachable only one step in: `CpuTopologyVariant` (the payload of
  `SystemInfoKey::CpuTopologyVariant`, so `system_info` cannot be
  called with that key without it), and `DynamicTrace`,
  `MultiSchedulingStatus`, `SystemLogger` (payloads of
  `SystemInfoValue` variants and fields of the `SystemInfo` struct
  `system_info_many` returns).
- `ConnectOptions`, `DistTokioError` (from `erly-erldist-tokio`) --
  `DistTokioError` is the `Connect` error payload; `ConnectOptions` is a
  `connect` argument.
- `Term` (from `erly-etf`) -- the term type this crate's public signatures
  take and return.
- `Rpc`, `ZeroCreation` (from `erly-rpc`) -- `Rpc` is the `with_adapter`
  argument; `ZeroCreation` is an error-variant payload.
- `NodeName` (from `erly-symbols`) -- the identity type this crate's
  public signatures take and return.

## Out of scope

### Out of domain

- **Node-bound construction** lives on the host crate
  (`erly-node-tokio`) as `Node::start_system_info_tokio` per
  ADR 0025, not on this client. The layer rule prevents this
  crate (layer 5) from depending on the node crate (layer 7);
  the Node-bound entry point cannot live here without violating
  that rule. The Node method is shipped for callers that need a real
  local pid and shared peer connection.
- **Differential oracle.** Adapter-crate per ADR 0016
  (adapter-crate oracle carve-out); the wire-format oracle
  lives in `erly-system-info` and `erly-etf`.
- **Connection pooling.** Compose with `erly-dist-pool-tokio`.
- **TLS transport.** Pass a TLS adapter via `with_adapter` or
  compose at the pool tier.

## Definition of done for v0.1

- `SystemInfoTokioClient` and `SystemInfoTokioClientError` implemented
  as documented.
- All ten async methods: `system_info`, `system_info_many`, `statistics`,
  `memory`, `memory_one`, `nodes`, `nodes_filtered`, `nodes_with_info`,
  `system_flag`, `schedulers_online`.
- `connect` (standalone, ADR 0022), `with_adapter` (ADR 0024), `peer`,
  `close`, `rpc_timeout`, `set_rpc_timeout`.
- `From<SystemInfoError>` and `From<DriveError<E>>` implemented.
- Re-exports of all codec types listed above.
- `tests/reply_unwrapping.rs` present and passing; inline error unit
  tests in `src/error.rs`; all without `#[ignore]`.
- `tests/lifecycle.rs` covers ordered reuse, recovery after decode
  errors, and clean driver shutdown.
- `tests/realotp.rs` exercises every public BIF method through a real
  async distribution connection.
- `tests/zero_creation.rs` proves invalid local identity is rejected
  before EPMD or handshake I/O.
- `("erly-system-info-tokio", 5)` in `crates/xtask/src/main.rs::layer_map`.
- `crates/erly-system-info-tokio` in root `Cargo.toml` members.
- All five preflight gates green.

## Trust model

Inherits from `erly-erldist-tokio`'s peer model. Cookie-authenticated peer;
reply terms decoded defensively via `From<SystemInfoError>`; client never
panics on unexpected input.

## Performance budget

Cold-path "don't be embarrassing". Bottleneck is the network round trip.
Benchmarks deferred per ADR 0015.

## Test strategy

- **Reply-unwrapping tests** (`tests/reply_unwrapping.rs`): happy-path
  decode for each BIF; `NodeDown` (adapter send error surfaces via
  waker drain), `BadRpc`, `UnexpectedReply` via `From<SystemInfoError>`;
  `schedulers_online` convenience wrapper; `system_info_many` empty-keys
  path and aggregation of ETS settings, SNIF entries, and the sequential
  tracer; `nodes` non-list atom decode.
- **Inline error unit tests** (`src/error.rs`): display contract for all
  error variants; `From<DriveError>` and `From<SystemInfoError>` impls.
  Per-decoder edge cases live in `erly-system-info`'s `tests/decoding.rs`.
- **Lifecycle tests** (`tests/lifecycle.rs`): ordered sequential calls,
  connection reuse after decode failure, and clean shutdown with no
  extra RPC.
- **Real-OTP tests** (`tests/realotp.rs`): connect through the async
  adapter and exercise every query and mutation method, restoring the
  changed VM flag before shutdown.
- **Identity guard** (`tests/zero_creation.rs`): zero creation fails
  before network I/O.
- **Oracle posture**: no oracle file. Per ADR 0016 (adapter-crate oracle
  carve-out), the wire-format oracle lives in `erly-system-info` and
  `erly-etf`.

## Runtime stance

Async (tokio). Layer 5, same-layer DAG over `erly-erldist-tokio` per
ADR 0009. No salsa. `Send + 'static` bounds on the adapter generic are
required by `AsyncClient::spawn`.
