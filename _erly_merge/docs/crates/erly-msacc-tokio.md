# erly-msacc-tokio

Status: ready
Release: v0.1
Layer: 5 (depends on `erly-symbols`, `erly-etf`,
`erly-msacc`, `erly-rpc`, `erly-rpc-tokio`, `erly-erldist`,
`erly-erldist-tokio`)
Peer-OTP: 19.0+ (per `msacc:available/0` `since` doc; default
range per `docs/stewardship/peer-otp-range.md`)

## What this crate is

The async tokio client for OTP's microstate-accounting API. The
async counterpart of `erly-msacc-blocking`: a tool builder calls
`MsaccTokioClient::sample(duration).await` to run a controlled
measurement window and get back an [`MsaccData`] value, or
`MsaccTokioClient::stats().await` for an instantaneous read,
without hand-assembling RPC envelopes or feeding raw bytes
through the static parser.

The component pieces already exist in the toolbox:

- `erly-rpc` builds `rpc:call` envelopes targeting
  `msacc:available/0`, `msacc:start/1`, and `msacc:stats/0`.
- `erly-rpc-tokio` drives the RPC correlation state machine via
  `AsyncClient<A, E>`, owned as a background tokio task.
- `erly-erldist-tokio` carries those envelopes over distribution.
- `erly-msacc` decodes the reply ETF term into typed
  [`MsaccData`].

What this crate adds is the async glue: a typed Duration-shaped
window, the choice between `sample` (windowed) and `stats`
(instantaneous), reply-shape unwrapping, and an
`AsyncClient`-owning connection type. Methods are `&self` (not
`&mut self`) because the interior state machine lives on the
background task.

The `sample` method uses `run_rpc_with_timeout` with an extended
deadline (`DEFAULT_RPC_TIMEOUT + duration`) to account for the
remote BIF blocking for the window duration; `duration_to_ms`
rounds up (ceiling division) so any non-zero `Duration` produces
a non-zero millisecond value on the wire.

This is the tokio client half of the `erly-msacc` capability
triplet (ADR 0029). The sans-io codec is `erly-msacc`; the
blocking sibling is `erly-msacc-blocking`. All three share the
same wire shape and method names.

References:

- `~/github/erlang/otp/lib/runtime_tools/src/msacc.erl`:
  - `available/0` (line 147): availability probe.
  - `start/1` (line 188): the `stop, reset, start, sleep, stop`
    window. Returns `true`. Blocks remotely for `Tmo`
    milliseconds.
  - `stats/0` (line 306): collects current accounting data
    tagged `'$type' => msacc_data`.
- `erly-msacc-blocking` is the prior-art sibling; this crate
  adopts its shape unchanged and documents tokio-specific
  differences in *Notes on design choices*.

See `docs/stewardship/capability-family-shape.md` for the
cross-crate shape conventions.

## Scope

A single connection type with three async BIF wrappers (one
windowed, two read-only), one options struct, and a typed error.

### Crate-wide shape

```text
pub struct MsaccTokioClient<A: AsyncAdapter + Send + 'static> { /* private */ }

impl MsaccTokioClient<erly_erldist_tokio::DistConnection> {
    /// Connect to a remote BEAM node and prepare for snapshots.
    /// Performs the full EPMD lookup + dist handshake, then
    /// synthesises the local caller identity for the RPC state
    /// machine. Standalone constructor per ADR 0022.
    pub async fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, MsaccTokioClientError>;

    /// Node-bound construction lives on the host crate per ADR 0025:
    /// see `Node::start_msacc_tokio` in `erly-node-tokio`. Deferred;
    /// lands when the first Node-hosted caller materialises.
}

impl<A: AsyncAdapter + Send + 'static> MsaccTokioClient<A> {
    /// ADR-0024 constructor for sharing an adapter across BIF
    /// families or wiring a non-default transport (TLS, bespoke);
    /// also backs `MockAsyncAdapter` unit tests.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self;

    /// The per-call RPC timeout. Default: 5s. For `sample(duration)`
    /// the effective deadline is this value plus `duration`.
    pub fn rpc_timeout(&self) -> Duration;

    /// Set the per-call RPC timeout.
    pub fn set_rpc_timeout(&mut self, timeout: Duration);

    /// The validated identity of the remote peer.
    pub fn peer(&self) -> &PeerInfo;

    /// Graceful shutdown of the async driver task.
    /// Equivalent to dropping the client; surfaced explicitly so
    /// callers can `await` the clean exit.
    pub async fn close(self);

    /// Probe `msacc:available/0`. Returns `true` if microstate
    /// accounting is available on the remote node.
    pub async fn available(&self) -> Result<bool, MsaccTokioClientError>;

    /// Run a controlled measurement window via `msacc:start(Tmo)`
    /// and return the resulting `msacc:stats/0` snapshot.
    /// The remote BEAM blocks for `duration`; the per-call RPC
    /// timeout for the start leg is `DEFAULT_RPC_TIMEOUT + duration`.
    /// `duration` must be non-zero; `Duration::ZERO` is rejected
    /// client-side with `InvalidWindow`.
    /// Returns `MsaccData` of kind `MsaccKind::Data`.
    pub async fn sample(&self, duration: Duration)
        -> Result<MsaccData, MsaccTokioClientError>;

    /// Read current accounting data without starting a window
    /// (pure `msacc:stats/0`). Returns `MsaccData` of kind
    /// `MsaccKind::Data`.
    pub async fn stats(&self) -> Result<MsaccData, MsaccTokioClientError>;
}
```

### Identity sources

Per ADR 0022, the standalone constructor synthesises a fabricated
`self_pid` against the supplied `HandshakeIdentity`. The Node-
bound constructor (anticipated on `erly-node-tokio` per ADR 0025)
is deferred; see Out of scope / Deferred.

### Error type

```text
#[derive(Debug, thiserror::Error)]
pub enum MsaccTokioClientError {
    /// Connect / dist-handshake failure during `connect`.
    Connect(erly_erldist_tokio::DistTokioError),
    /// Mid-call control-plane error from the underlying AsyncAdapter.
    Adapter(Box<dyn StdError + Send + Sync>),
    /// The remote node wrapped the reply in a `{badrpc, Reason}` envelope.
    BadRpc { call: &'static str, reason: Box<Term> },
    /// RPC reply was an unexpected shape.
    UnexpectedReply { call: &'static str, term: Box<Term> },
    /// Reply could not be decoded by `erly-msacc`.
    Decode { call: &'static str, source: MsaccError },
    /// Caller passed `Duration::ZERO` to `sample`.
    InvalidWindow(&'static str),
    /// The connection did not negotiate `DFLAG_SPAWN`.
    SpawnNotNegotiated(SpawnNotNegotiated),
    /// Round-trip exceeded the per-call timeout (window-aware for `sample`).
    RpcTimeout { call: &'static str },
    /// Dist channel closed before the reply arrived.
    NodeDown { call: &'static str },
    /// The caller-supplied `HandshakeIdentity` carried `creation == 0`.
    ZeroCreation(ZeroCreation),
    /// The async driver task exited unexpectedly while the call was
    /// in flight. Tokio-specific variant (no analogue in the blocking
    /// sibling, which returns typed adapter errors directly).
    DriverGone { call: &'static str },
}
```

`MsaccTokioClientError` implements `From<DriveError<A::Error>>`
(required by `AsyncClient<A, MsaccTokioClientError>`):
- `DriveError::Timeout` -> `RpcTimeout`
- `DriveError::NodeDown` -> `NodeDown`
- `DriveError::Adapter` -> `Adapter`
- `DriveError::DriverGone` -> `DriverGone`

### Behavioural guarantees

All six behavioural guarantees from `erly-msacc-blocking` carry
over unchanged:

1. **No remote state leak from `sample`.** `msacc:start(Tmo)`
   always finishes with the runtime flag turned back off on the
   BEAM side.
2. **`stats()` is non-mutating.** Works whether or not
   accounting is currently enabled (see the blocking sibling's
   Guarantee 2 for the ERTS source reference).
3. **Window timeouts scale with `duration`.** The internal
   per-call envelope timeout is added to the `duration` argument
   for `sample` calls.
4. **Concurrent safe (unlike blocking sibling).** Methods take
   `&self`; the `AsyncClient` interior state machine is
   `Send`; multiple callers may issue concurrent calls on one
   `MsaccTokioClient`. Sequential calls on the same client are
   also supported.
5. **Decode errors do not invalidate the connection.** A
   `Decode` error ends the call but leaves `MsaccTokioClient`
   usable. Errors at the dist layer (`Adapter`, `Connect`,
   `NodeDown`, `DriverGone`) invalidate the connection.
6. **Two-step envelope handling.** `available()` expects a bare
   atom; `sample` and `stats` expect a direct list reply from
   `msacc:stats/0` (no `{ok, _}` envelope). Anything else is
   `UnexpectedReply`.

## Out of scope

### Out of domain

- **Standalone `start` / `stop` / `reset` primitives.** These
  flip a system-wide flag with no per-instance ownership.
  Same reasoning as the blocking sibling's out-of-domain
  section.
- **`stats/2` analysis transformations.** Pure data
  manipulations over an `MsaccData` value. Wrapping as RPC
  would round-trip data we already have client-side; the
  caller can compute them from the typed counters.
  `erly-msacc` classifies them as out-of-domain for the
  same reason.
- **`to_file` / `from_file` / `print*` helpers.** I/O and
  formatting; out-of-domain for a live RPC adapter. The
  group-leader hang hazard from the blocking sibling also
  applies here.
- **Multi-node fan-out.** "Sample msacc on every node" composes
  `erly-cluster` with one `MsaccTokioClient` per node.
- **Salsa.** ADR 0003.
- **Blocking I/O -- handled by the sibling `erly-msacc-blocking`
  per ADR 0028. This crate is tokio-only.**
- **Logging.** Return data; don't log.

### Deferred (with engineering reason)

- **Node-bound construction (`Node::start_msacc_tokio`).** Per
  ADR 0025, the Node-bound constructor lives on `erly-node-tokio`
  at layer 7; this crate is layer 5 and cannot carry that dep.
  *Engineering reason:* the `start_msacc_tokio` entry point has
  not been added to `erly-node-tokio`. The blocking sibling's
  `start_msacc_blocking` shipped on `erly-node-blocking`; the
  tokio equivalent follows the same pattern when added.
- **Standalone `start` / `stop` / `reset` with per-instance
  lifecycle ownership.** Same engineering reason as the blocking
  sibling: per-instance RAII cannot solve the "two callers,
  one system flag" coordination problem alone.
- **Differential reset.** Requires `reset()` exposure; lands
  with the standalone lifecycle work.
- **Criterion benchmarks.** Per ADR 0015. The hot path is
  per-call ETF decode owned by `erly-etf` and `erly-msacc`.
  Trigger: a sustained snapshot workload that pressures
  wrapper overhead.

## Definition of done for v0.1

- `MsaccTokioClient::connect`, `available`, `sample`, `stats`,
  `rpc_timeout`, `set_rpc_timeout`, `peer`, `close` implemented
  as documented.
- `MsaccTokioClientError` defined with all listed variants,
  including `DriverGone` (tokio-specific; no analogue in the
  blocking sibling).
- `From<DriveError<E>> for MsaccTokioClientError` implemented
  (required by `AsyncClient`).
- Layer 5 entry in `crates/xtask/src/main.rs::layer_map` with
  explicit edges to `erly-rpc` (4), `erly-rpc-tokio` (5,
  same-layer per ADR 0009), `erly-erldist` (4),
  `erly-erldist-tokio` (5, same-layer per ADR 0009),
  `erly-msacc` (3), `erly-symbols` (1), `erly-etf` (2).
- `_internals` module exposing `duration_to_ms`,
  `sample_start_timeout`, and the three `encode_*_call`
  functions for test-seam access.
- Unit tests in `src/error.rs` (10 tests):
  - `UnexpectedReply` / `Decode` / `InvalidWindow` /
    `SpawnNotNegotiated` display.
  - `From<DriveError>`: `Timeout` -> `RpcTimeout`,
    `NodeDown` -> `NodeDown`.
  - `Adapter` / `RpcTimeout` / `NodeDown` / `Connect` display
    checks.
- 19 integration tests in `tests/reply_unwrapping.rs` using
  `MockAsyncAdapter`:
  - `available()` true / false atom handling.
  - `available()` malformed (integer, tuple) -> `UnexpectedReply`.
  - `sample` start leg not `true` -> `UnexpectedReply`.
  - `stats` valid list -> decoded `MsaccData`.
  - `stats` empty list (`Nil`) -> zero-thread `MsaccData`.
  - `stats` malformed (atom, tuple, improper list) ->
    `UnexpectedReply`.
  - `stats` list with malformed thread map -> `Decode`.
  - `sample` success path (start `true` + valid stats list) ->
    `MsaccData` with one thread.
  - BadRpc detection for `available`, `start`, `stats`.
  - Adapter send error -> `NodeDown` (async: driver drains
    wakers, surfaces as `NodeDown` not `Adapter`).
  - Decode error does not prevent subsequent call.
- No separate oracle file. Per ADR 0016 (adapter-crate oracle
  carve-out), the wire-format oracle is owned by `erly-msacc`
  and `erly-etf`. This crate's added value is RPC encoding
  (covered by encoding helpers in `_internals`) and lifecycle
  wrapping (covered by the mock-adapter test suite).
- All five gates green (build, test, clippy, fmt, check-layers).
- Scope-doc Status set to `ready` (Release: v0.1) and the
  per-crate at-a-glance row in `02-roadmap.md` updated.

## ADR-0008 oracle posture

**N/A per ADR 0016** (adapter-crate oracle carve-out). This crate
is an adapter over `erly-msacc`'s format oracle and `erly-etf`'s
ETF oracle. The wire-format differential oracle lives in those
foundation crates. This crate's added value -- RPC envelope
encoding and lifecycle wrapping -- is covered by the mock-adapter
unit tests.

## Trust model

The remote node is a BEAM the user has chosen to connect to,
authenticated via cookie at the dist layer. Same-access caveat
applies. `available` and `stats` are read-only. `sample` toggles
the system-wide msacc flag during its window but always restores
prior state via the BIF's own design.

## Performance budget

- Workload: a snapshot every N seconds (typical: 1-60s interval)
  or one ad-hoc `sample(window)` per diagnostic pass.
- Per-call cost is dominated by the remote BIF's measurement plus
  ETF decode owned by `erly-etf` and `erly-msacc`.
- Budget: per-call wrapper overhead under 100 microseconds at
  typical reply sizes (same bar as the blocking sibling).
- Memory: O(reply size). No streaming at v0.1.
- Benchmarks: deferred per ADR 0015. Trigger: a caller with a
  sustained snapshot workload that pressures wrapper overhead.

## Test strategy

- **Unit tests** in `src/error.rs` for error display, `From`
  conversions, and per-variant coverage.
- **Mock-adapter integration tests** in `tests/reply_unwrapping.rs`
  using `MockAsyncAdapter` from `erly-otp-harness` to exercise
  the encode -> `AsyncClient` -> decode path end-to-end.
- **No fuzz target.** Wire-format fuzzing is owned by `erly-etf`
  and `erly-msacc`.
- **No proptest at v0.1.** Encoding combinatorics are tiny.
- **No real-OTP integration test in this crate.** The OTP-
  verified round-trip live path is covered by `erly-msacc-
  blocking`'s real-OTP integration test; the wire shape and
  decode path are identical across the two clients (both
  delegate to `erly_msacc::parse_term`). A real-OTP tokio
  integration test is welcome as a follow-on once
  `erly-erldist-tokio` and `erly-rpc-tokio` carry their own
  oracle-backed CI.

## Runtime stance

I/O-allowed (Layer 5): owns an `AsyncClient` that wraps an
async `DistConnection` task. Tokio-only; no blocking I/O.
Dependencies: `erly-symbols`, `erly-etf`, `erly-msacc`,
`erly-rpc`, `erly-rpc-tokio`, `erly-erldist`, `erly-erldist-
tokio`, `thiserror`, `tokio` (features: `sync`, `time`, `rt`,
`macros`). No salsa, no logging. `Send`.

## Open questions

1. **Concurrent `sample` interleaving.** Same concern as the
   blocking sibling (Guarantee 4 there covers sequential use;
   here methods are `&self` so concurrent callers are
   structurally possible). Two callers running `sample`
   concurrently against the same node could see their start
   windows overlap -- this is a remote-side property, not
   fixable in the wrapper. The same coordination question
   underlies the deferred standalone-primitives entry.
2. **Real-OTP integration test.** Covered by the blocking
   sibling today. A tokio-native real-OTP test follows once
   `erly-erldist-tokio` and `erly-rpc-tokio` carry their own
   oracle-backed CI; not a v0.1 blocker.

## Notes on design choices

- **`&self` methods (vs `&mut self` in the blocking sibling).**
  The `AsyncClient` interior state machine is `Send` and lives
  on a background task; the outer `MsaccTokioClient` carries
  only an `AsyncClient` handle and `PeerInfo`. No mutable
  state at the wrapper level; `&self` is correct. The blocking
  sibling uses `&mut self` because `BlockingClient`'s state
  machine is synchronous and in-line.
- **`DriverGone` variant.** The async model spawns a background
  task to own the adapter I/O; if that task exits unexpectedly,
  the wrapper receives a `DriverGone` signal distinct from a
  normal `NodeDown`. The blocking sibling has no analogue
  because the state machine is synchronous. Typed here rather
  than collapsed into `Adapter` so callers can distinguish
  "adapter returned an error" from "the task died unexpectedly."
- **Adapter send errors surface as `NodeDown` (not `Adapter`).**
  In the async model, when `send` fails the driver task drains
  pending wakers with `Status::Unknown`, which maps to
  `DriveError::NodeDown`. This is an async-tier design
  consequence (the blocking path returns typed adapter errors
  directly); documented in the test that exercises it.
- **`duration_to_ms` rounds up (ceiling division).** `Duration::as_millis`
  truncates; a sub-millisecond `Duration` would be truncated to
  0 ms, silently bypassing the `InvalidWindow` guard and turning
  a near-zero window into a `msacc:start(0)` call. Ceiling
  division preserves the non-zero invariant for any `duration`
  that passes the `is_zero()` check.
- **No `Drop` cleanup RPC.** Same reasoning as the blocking
  sibling: `available` and `stats` are read-only; `sample`
  self-cleans on the BEAM side. Dropping the client shuts down
  the async driver task and closes the dist socket.
- **Window-timeout arithmetic baked into `sample`.** Without
  `DEFAULT_RPC_TIMEOUT + duration` the deadline would expire
  before the remote window finishes. Hard-coded baseline plus
  user-supplied window is the simplest correct shape.

## Cross-references

- **Blocking sibling.** `erly-msacc-blocking` for synchronous
  workflows; same wire shape and method names.
- **Sans-io codec.** `erly-msacc` for static file decoding and
  the `MsaccData` output type.
- **Async transport.** `erly-erldist-tokio` for the underlying
  async dist connection; `erly-rpc-tokio` for the `AsyncClient`
  correlation state machine.
- **Multi-peer.** Drive multiple `MsaccTokioClient` instances
  from a `erly-dist-pool-tokio::Pool` for cluster-wide
  microstate snapshots.
- **Discovery + fan-out.** `erly-cluster-strategy` for peer
  discovery; `erly-cluster-fanout` for "snapshot scheduler
  microstate on every cluster member."
