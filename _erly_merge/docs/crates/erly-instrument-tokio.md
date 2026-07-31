# erly-instrument-tokio

Status: ready
Release: v0.1
Layer: 5 (depends on `erly-symbols`, `erly-etf`,
`erly-instrument`, `erly-instrument-blocking`, `erly-rpc`,
`erly-rpc-tokio`, `erly-erldist`, `erly-erldist-tokio`)
Peer-OTP: 27.0+ (inherits `erly-instrument`; the BIFs exist
earlier, but the typed bucket semantics documented by the base
crate are OTP 27+)

## What this crate is

The async tokio counterpart of `erly-instrument-blocking`. A tool
builder calls `InstrumentTokioClient::allocations(&opts).await` or
`InstrumentTokioClient::carriers(&opts).await` and gets back a
typed `Allocations` or `Carriers` value -- the same shapes
`erly-instrument` produces from a saved ETF blob -- without
hand-assembling RPC envelopes or feeding raw bytes through the
static parser.

The component pieces already exist in the toolbox:

- `erly-instrument-blocking::_internals` provides the wire
  encoders (`encode_allocations_call`, `encode_carriers_call`) and
  the options types (`AllocationsOptions`, `CarriersOptions`,
  `AllocationFlags`). Re-shared so the two clients stay in sync
  without duplicating encoding logic.
- `erly-rpc-tokio` drives the RPC correlation via
  `AsyncClient<A, E>`, which owns the adapter task, the per-call
  timeout, and the reply-routing state machine.
- `erly-erldist-tokio` carries the envelopes over distribution.
- `erly-instrument` decodes the reply ETF term into typed
  `Allocations` / `Carriers` values and provides the
  `InstrumentError` vocabulary.

What this crate adds over those pieces is the typed query surface:
`InstrumentTokioClient<A>` wraps `AsyncClient` and exposes
`allocations` and `carriers` as typed `async fn` that pre-check
the reply for `{error, not_enabled}` and `{badrpc, _}` before
handing the term to the static parser.

This is the third crate in the ADR-0029 capability triplet for
`instrument`: `erly-instrument` (sans-io codec),
`erly-instrument-blocking` (sync client), `erly-instrument-tokio`
(async client).

Tool builders reach for this crate when they need:

- An async allocator-state monitor that polls `instrument:allocations`
  / `instrument:carriers` on a `tokio::time::interval` without
  blocking a thread per snapshot.
- An async diagnostic harness that embeds alongside other async
  services (tracing, metrics) without a dedicated blocking thread.
- A drop-in async counterpart to `erly-instrument-blocking` in a
  tokio-first tool chain.

References:

- `~/github/erlang/otp/lib/runtime_tools/src/instrument.erl`:
  `allocations/0,1` (lines 89-190), `carriers/0,1` (lines 285-371).
- `erly-instrument-blocking` scope doc: structural template;
  see that doc for the full behavioural guarantees and design
  rationale that apply equally here.

## Scope

A single async connection type with two BIF wrappers, two options
structs (re-exported from the blocking sibling), and a typed error.

### Crate-wide shape

```text
pub struct InstrumentTokioClient<A: AsyncAdapter + Send + 'static> { /* private */ }

impl InstrumentTokioClient<DistConnection> {
    /// Connect to a remote BEAM node and prepare for async snapshots.
    /// Standalone constructor per ADR 0022 (fabricated self_pid).
    pub async fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, InstrumentTokioClientError>;

    /// Node-bound construction lives on the host crate per ADR 0025:
    /// `erly_node_tokio::Node::start_instrument_tokio` borrows a real
    /// local pid and mailbox from the Node's process registry and returns
    /// `(InstrumentTokioClient, Pid, AsyncMailbox)`.
}

impl<A: AsyncAdapter + Send + 'static> InstrumentTokioClient<A> {
    /// ADR-0024 constructor: adapter sharing / non-default transport;
    /// also backs `MockAsyncAdapter` tests.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self;

    /// Snapshot `instrument:allocations/1` per `opts`.
    /// Returns the same typed shape `erly_instrument::parse_allocations_term`
    /// produces from a saved ETF blob; surfaces the `{error, not_enabled}`
    /// signal as [`InstrumentTokioClientError::NotEnabled`].
    pub async fn allocations(
        &self,
        opts: &AllocationsOptions,
    ) -> Result<Allocations, InstrumentTokioClientError>;

    /// Snapshot `instrument:carriers/1` per `opts`.
    pub async fn carriers(
        &self,
        opts: &CarriersOptions,
    ) -> Result<Carriers, InstrumentTokioClientError>;

    /// The per-call RPC timeout. Defaults to 5s.
    pub fn rpc_timeout(&self) -> Duration;

    /// Set the per-call RPC timeout. Applies to every subsequent query.
    pub fn set_rpc_timeout(&mut self, timeout: Duration);

    /// Peer info / negotiated dist flags.
    pub fn peer(&self) -> &PeerInfo;

    /// Graceful shutdown of the async driver task.
    ///
    /// Sends `DriverCmd::Shutdown` and awaits the driver task's exit
    /// before returning; on success the task has finished. Distinct
    /// from drop: dropping the client closes the mpsc command channel
    /// and returns immediately, and the task exits asynchronously when
    /// it next observes the closed channel. Both paths eventually stop
    /// the task; only `close` guarantees task completion before the
    /// call returns.
    pub async fn close(self);
}
```

### Options shapes

Re-exported from `erly-instrument-blocking`; identical shapes.

```text
pub use erly_instrument_blocking::{AllocationFlags, AllocationsOptions, CarriersOptions};
```

See `erly-instrument-blocking` scope doc for field documentation.
These are forwarded verbatim to the same `encode_allocations_call`
/ `encode_carriers_call` wire encoders; no tokio-specific delta.

### Identity sources

Per ADR 0022. The standalone `connect` constructor synthesises a
fabricated `self_pid` from the supplied `HandshakeIdentity`
(creation must be non-zero per ADR 0012). Node-bound construction is
available as `erly_node_tokio::Node::start_instrument_tokio`.

### Error type

```text
#[derive(Debug, thiserror::Error)]
pub enum InstrumentTokioClientError {
    /// Connect / dist-handshake failure during `connect`.
    Connect(erly_erldist_tokio::DistTokioError),
    /// Mid-call control-plane error from the underlying AsyncAdapter.
    Adapter(Box<dyn StdError + Send + Sync>),
    /// RPC reply was an unexpected shape (not `{ok, _}` or
    /// `{error, not_enabled}`).
    UnexpectedReply { call: &'static str, term: Box<Term> },
    /// Remote BIF returned `{error, not_enabled}`.
    NotEnabled { call: &'static str },
    /// `{ok, Term}` reply could not be decoded by `erly-instrument`.
    Decode { call: &'static str, source: InstrumentError },
    /// Remote `rpc:call/4` returned `{badrpc, Reason}`.
    BadRpc { call: &'static str, reason: Box<Term> },
    /// The underlying connection did not negotiate `DFLAG_SPAWN`.
    SpawnNotNegotiated(SpawnNotNegotiated),
    /// Round-trip exceeded the per-call timeout.
    RpcTimeout { call: &'static str },
    /// Dist channel closed before the reply arrived.
    NodeDown { call: &'static str, reason: ClosedReason },
    /// `HandshakeIdentity` carried `creation == 0` (ADR 0012).
    ZeroCreation(ZeroCreation),
    /// The async driver task ended while the call was in flight.
    /// Surfaces when `AsyncClient`'s internal task drops the sender
    /// before writing a reply (panic, explicit shutdown, or command
    /// channel close).
    DriverGone { call: &'static str },
}
```

`DriverGone` is an async-tier addition absent from the blocking
sibling. It maps from `DriveError::DriverGone` when the background
adapter task ends while an RPC is in flight (distinct from
`NodeDown`, which is a dist-layer close, and `Adapter`, which is an
adapter-side I/O error). `DriveError::SpawnNotNegotiated` maps to the
`SpawnNotNegotiated` variant, not to `DriverGone`: the driver never
started, so the condition is a `DFLAG_SPAWN` negotiation fault rather
than a task that died.

### Behavioural guarantees

Identical to `erly-instrument-blocking` with the following async
deltas:

1. **Stateless on the remote.** Read-only BIFs; no cleanup RPC on
   drop; dropping the client triggers an async shutdown command to
   the driver task.
2. **Reentrant across calls.** `&self` receivers; the underlying
   `AsyncClient` serialises concurrent callers internally.
   `InstrumentTokioClient` does not expose concurrent parallelism
   over the same dist connection -- call ordering is FIFO per the
   `AsyncClient` implementation.
3. **`NotEnabled` is operational, not fatal.** Same semantics as
   the blocking sibling; surfaced as a typed variant.
4. **Decode errors do not invalidate the connection.** A `Decode`
   error leaves the client usable. `NodeDown` and adapter errors
   do not -- the caller must reconnect.
5. **Cancellation-state-safe.** Dropping `allocations` / `carriers`
   futures is state-safe: `AsyncClient` leaves the correlation
   table consistent. Not promptly cancellable at the closure
   running on the worker task until an inter-operation checkpoint
   (see `06-concurrency-direction.md` cancellation section).

## Out of scope

### Out of domain

- **In-place histogram reshaping.** Caller logic.
- **Aggregation across nodes.** Single-node; compose with
  `erly-dist-pool-tokio` for cluster-wide snapshots.
- **Tagging configuration changes.** Requires node restart; out
  of reach for a live-query client.
- **Logging.** Foundation rule: return data, don't log.
- **Sync / blocking access.** Use `erly-instrument-blocking`.
- **TLS transport.** Out of domain; swap in
  `erly-erldist-tls-tokio::TlsDistConnection` via the `A:
  AsyncAdapter` generic.

### Deferred (with engineering reason)

- **Criterion benchmarks.** Per ADR 0015. Hot-path cost is the
  network round-trip and ETF decode owned by `erly-etf` /
  `erly-instrument`; the wrapper overhead is one `AsyncClient`
  dispatch per call. *Trigger:* a caller with a high-frequency
  async snapshot workload that pressures wrapper overhead.
- **Streaming / paginated snapshots.** Same engineering reason
  as the blocking sibling: OTP's BIFs return monolithic terms;
  synthesised pagination would require multiple calls with
  `scheduler_ids` partitions, introducing a time-skew the
  single-call snapshot avoids. *Speculative ergonomics:* the
  manual partitioning path covers the use case; a built-in
  iterator is sugar on the complete surface.
- **Per-call read-timeout override.** v0.1 exposes a per-client
  timeout via `set_rpc_timeout` (5s default, matching the
  blocking sibling). *Speculative ergonomics:* per-method-call
  timeout override is sugar on the per-client knob -- a caller
  can set, call, reset. Waits for a caller to justify the
  signature widening.

## ADR-0008 oracle posture

**N/A** -- citing ADR 0016 (adapter-crate oracle carve-out).

This crate is the async adapter tier over `erly-instrument` (the
format crate that owns the differential oracle). The format-decoder
bias risk is upstream. The wire encoding path is shared with the
blocking sibling via `erly-instrument-blocking::_internals`; golden
ETF unit tests for encoding live in that crate. This crate's value
over the underlying pieces is the `AsyncClient` wiring and reply
pre-check logic, which is fully covered by the
`MockAsyncAdapter`-backed tests in `tests/reply_unwrapping.rs`.

The same carve-out applies as the blocking sibling: no separate
oracle file at this tier.

## Definition of done for v0.1

- `InstrumentTokioClient::connect`, `allocations`, `carriers`,
  `rpc_timeout`, `set_rpc_timeout`, `peer`, `close` implemented
  as documented.
- `with_adapter` ADR-0024 constructor (adapter sharing / non-default
  transport; also backs `MockAsyncAdapter` unit tests).
- `InstrumentTokioClientError` with all eleven variants
  (`Connect`, `Adapter`, `UnexpectedReply`, `NotEnabled`,
  `Decode`, `BadRpc`, `SpawnNotNegotiated`, `RpcTimeout`,
  `NodeDown`, `ZeroCreation`, `DriverGone`) and
  `From<DriveError<E>>` bridge.
- Re-exports of `AllocationsOptions`, `CarriersOptions`,
  `AllocationFlags` from `erly-instrument-blocking`; full
  `erly-instrument` output types (`Allocations`, `Carriers`,
  `OriginEntry`, `TypeHistogram`, `AllocationOrigin`,
  `CarrierEntry`, `CarrierAllocation`, `InstrumentError`)
  re-exported so callers need no direct dep on the upstream
  crates.
- Re-exports of `AsyncAdapter`, `DFlags`, `HandshakeIdentity`,
  `HandshakeRole`, `PeerInfo`, `ConnectOptions`.
- Re-exports of `DecodeError`, `Term` (from `erly-etf`);
  `SpawnNotNegotiated`, `ZeroCreation` (from `erly-rpc`); `Atom`,
  `Pid`, `Port` (from `erly-symbols`), so callers pattern-matching
  the error variants and origin shapes need no direct dependency on
  those crates.
  `Rpc` (from `erly-rpc`); `NodeName` (from `erly-symbols`);
  `DistTokioError` (from `erly-erldist-tokio`, carried by `Connect`).
  `InstrumentError` (from `erly-instrument`, sourced by `Decode`).
- Layer 5 entry confirmed in `crates/xtask/src/main.rs::layer_map`
  with same-layer DAG edge to `erly-erldist-tokio` (ADR 0009).
- 13 unit tests in `src/error.rs` covering per-variant
  `Display`, `From<DriveError<_>>` mapping, and `From<SpawnNotNegotiated>`.
- 14 integration tests in `tests/reply_unwrapping.rs` using
  `MockAsyncAdapter`: `allocations` and `carriers` success paths,
  `{error, not_enabled}` -> `NotEnabled`, bare-atom and
  other-error-reason -> `UnexpectedReply`, `{badrpc, _}` -> `BadRpc`,
  adapter-send-failure -> `NodeDown`, and driver panic -> `DriverGone`.
- All five gates green (build, test, clippy, fmt, check-layers).
- Scope-doc Status set to `ready (v0.1)` and the per-crate
  at-a-glance row in `02-roadmap.md` updated.

## Trust model

Same as `erly-instrument-blocking`. The remote node is a BEAM the
user has chosen to connect to, authenticated via cookie at the dist
layer. Same-access caveat applies. Both BIFs are read-only; there
is no remote state to leak or poison. RPC replies are
typed-error-mapped; no panics on malformed remote responses.

## Performance budget

- Workload: snapshots on a tokio interval (typical: 1-60s). Per-call
  cost is dominated by the BIF's gather phase on the remote and
  ETF decode, both owned upstream.
- Budget: per-call overhead from this crate (RPC encode + reply
  pre-check + `AsyncClient` dispatch) under 100 microseconds at
  typical reply sizes.
- Memory: O(reply size). The decoder allocates the full
  `Allocations` / `Carriers` value; v0.1 does not stream.
- "Don't be embarrassing": a 1-Hz async snapshot loop on a
  modestly-sized BEAM delivers without the wrapper becoming the
  bottleneck.
- Benchmarks: deferred per ADR 0015. Trigger: a caller with a
  sustained-snapshot workload that pressures wrapper overhead.

## Test strategy

- **Unit tests** (13, `src/error.rs`): `Display` strings for each
  error variant include the relevant context (`call` name, adapter
  message); `From<DriveError<_>>` mapping; `From<SpawnNotNegotiated>`
  conversion.
- **`MockAsyncAdapter`-backed integration tests** (14,
  `tests/reply_unwrapping.rs`): drive the full `AsyncClient` ->
  pre-check -> static-parser path end-to-end for each reply
  shape. Covers `allocations` and `carriers` success paths,
  `NotEnabled`, `UnexpectedReply` (bare atom and unknown error
  reason), `BadRpc`, and `NodeDown` (adapter send failure drains
  wakers), and `DriverGone` (driver panic while a call is in flight).
- **No differential oracle.** Per ADR 0016 (adapter-crate oracle
  carve-out), the format-decoder oracle is owned by
  `erly-instrument`. Wire-encoding golden tests live in
  `erly-instrument-blocking`, which this crate re-uses via
  `_internals`.
- **No fuzz target.** Wire-format fuzzing is owned by `erly-etf`
  and `erly-instrument`.
- **Sibling-differential.** The blocking and tokio clients share
  `encode_allocations_call` / `encode_carriers_call`; encoding
  divergence is structurally prevented. Reply-unwrapping parity is
  verified by the symmetric `tests/reply_unwrapping.rs` files in
  both crates.

## Runtime stance

Tokio async (Layer 5). Owns an `AsyncClient<A,
InstrumentTokioClientError>` which spawns a background adapter task
on construction. `allocations` and `carriers` are `async fn`; the
drive loop runs as a tokio task. `Send` (adapter bound is `A:
AsyncAdapter + Send`). No blocking I/O; no `std::thread::spawn`.
Deps: `erly-symbols`, `erly-etf`, `erly-instrument`,
`erly-instrument-blocking` (wire encoders + options types),
`erly-rpc`, `erly-rpc-tokio`, `erly-erldist`, `erly-erldist-tokio`,
`thiserror`, `tokio` (features: `sync`, `time`, `rt`, `macros`).
`#![forbid(unsafe_code)]`.

## Open questions

1. **Concurrent call ordering.** `AsyncClient` serialises callers
   internally (FIFO per the implementation); callers issuing
   concurrent `allocations` and `carriers` futures get results in
   call-initiated order, not reply-arrived order. Documented to
   spare the next caller a debug session. No design change needed.
2. **`DriverGone` vs `NodeDown` distinguishability.** On adapter
   send failure the driver drains wakers as `NodeDown`; if the
   driver task ends for another reason, `DriverGone` fires. A
   caller that catches `NodeDown` does not need a separate
   `DriverGone` arm for reconnect logic; both indicate "connection
   lost, reconnect." Documented; revisit if a caller needs to
   distinguish the two shutdown paths.

## Notes on design choices

- **`&self` receivers on `allocations` / `carriers` (vs `&mut self`
  in the blocking sibling).** `AsyncClient` serialises callers
  behind a channel; mutation does not need to be visible at the
  `InstrumentTokioClient` level. The blocking sibling uses `&mut
  self` because `BlockingClient` mutates its sequence counter
  directly. The difference is internal; both prevent concurrent
  use of the same connection.
- **Re-exporting options types from `erly-instrument-blocking`.**
  Rather than duplicating `AllocationsOptions` / `CarriersOptions`
  / `AllocationFlags` in this crate, we re-export from the blocking
  sibling. The wire encoders (`encode_allocations_call`,
  `encode_carriers_call`) live in `erly-instrument-blocking::_internals`
  and are shared. This keeps the two clients in sync by
  construction and avoids the three-types / three-modules drift
  problem. Callers that use both blocking and tokio clients need
  only one import path.
- **`DriverGone` as a distinct variant.** The blocking error type
  has no analogue because a blocking `BlockingClient` does not
  spawn a background task -- errors surface as direct I/O returns.
  `AsyncClient`'s background task can exit for reasons unrelated to
  the network (task panic, runtime shutdown), which the blocking
  model cannot produce. `DriverGone` is the typed signal for that
  case rather than `NodeDown` (a dist-layer event) or `Adapter`
  (an adapter I/O error).
- **Layer 5 same-layer DAG over `erly-erldist-tokio`.** Same
  reasoning as `erly-instrument-blocking` vs `erly-erldist-blocking`:
  this crate owns the connection directly and is adapter-flavoured.
  The only async-tier difference is the dep is `erly-erldist-tokio`
  rather than `erly-erldist-blocking`. ADR 0009 allows same-layer
  DAGs; the layer rule is satisfied.
