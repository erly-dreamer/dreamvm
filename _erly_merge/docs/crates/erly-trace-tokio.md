# erly-trace-tokio

Status: ready (v0.1)
Release: v0.1
Layer: 5 (depends on `erly-symbols`, `erly-etf`,
`erly-trace-events`, `erly-tracer-client`, `erly-trace-blocking`,
`erly-rpc`, `erly-rpc-tokio`, `erly-erldist`, `erly-erldist-tokio`)
Peer-OTP: 20.0+ (dbg port-based tracer API stabilised in OTP 20;
default range per `docs/stewardship/peer-otp-range.md`)

## What this crate is

The async tokio client for the OTP `dbg` tracer. A tool builder calls
`TraceTokioClient::trace(&recipe).await` to start a trace session, then
drives it by calling `session.next_event().await` in a loop.

The async counterpart of `erly-trace-blocking`. Control-plane RPCs
(setup and teardown) use `AsyncClient` from `erly-rpc-tokio`. The
tracer data stream is a blocking `std::net::TcpStream` driven inside
`tokio::task::spawn_blocking`; `erly-tracer-client` is built on
`std::io::Read` and does not require an async `Read` adapter for v0.1.

The component pieces:

- `erly-trace-blocking` provides the recipe encoders, `Recipe`, `Limits`,
  `Pattern`, `ProcessSelector`, and `ProcessFlags` types.
- `erly-rpc-tokio` drives the control-plane RPC correlation.
- `erly-erldist-tokio` carries the envelopes over distribution.
- `erly-tracer-client` decodes the binary frame stream from the remote
  `dbg` trace port.
- `erly-trace-events` provides the typed `TraceEvent` output.

References:

- `~/github/erlang/otp/lib/runtime_tools/src/dbg.erl`:
  `trace_port/2` (line ~320), `tracer/2` (line ~241),
  `tp/4`, `tpl/4` (lines ~534, ~631), `p/2` (line ~1647),
  `stop/0` (line 1723); `stop_clear/0` (line 1756, deprecated alias).

## In scope

```text
pub struct TraceTokioClient<A: AsyncAdapter + Send + 'static> { /* private */ }

impl TraceTokioClient<erly_erldist_tokio::DistConnection> {
    // Standalone constructor per ADR 0022 (fabricated self_pid).
    pub async fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &erly_erldist_tokio::ConnectOptions,
    ) -> Result<Self, TraceTokioClientError>;
}

impl<A: AsyncAdapter + Send + 'static> TraceTokioClient<A> {
    /// Test-only entry point; production code calls `connect`.
    /// `#[doc(hidden)]`.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self;

    // Per-client RPC timeout (default 5 s). Applies to every control-plane RPC.
    pub fn rpc_timeout(&self) -> Duration;
    pub fn set_rpc_timeout(&mut self, timeout: Duration);

    pub fn peer(&self) -> &PeerInfo;
    pub async fn close(self);

    pub async fn trace(
        &mut self,
        recipe_cfg: &Recipe,
    ) -> Result<TraceTokioSession<'_, A>, TraceTokioClientError>;
}

pub struct TraceTokioSession<'a, A: AsyncAdapter + Send + 'static> { /* private */ }

impl<'a, A: AsyncAdapter + Send + 'static> TraceTokioSession<'a, A> {
    /// Pull the next typed event. Awaits on a spawn_blocking-driven
    /// TcpStream. Returns `Ok(None)` on clean stop (remote tracer
    /// closed or `stop()` called).
    pub async fn next_event(&mut self) -> Result<Option<TraceEvent>, TraceTokioClientError>;

    /// Stop early. Issues `dbg:stop()` RPC and closes the
    /// tracer-port TCP connection. Returns a `TraceSummary`.
    pub async fn stop(self) -> Result<TraceSummary, TraceTokioClientError>;
}

/// Outcome of a [`TraceTokioSession`].
#[derive(Debug, Clone)]
pub struct TraceSummary {
    pub stop_reason: StopReason,
}

/// Reason a [`TraceTokioSession`] ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    RemoteClosed,
    UserStop,
    Error,
}
```

Note: `TraceSummary` and `StopReason` are defined independently in this crate
(not re-exported from `erly-trace-blocking`), because the blocking and tokio
session lifecycles differ (`LimitTracker` enforcement is deferred here). Type
identity is a pre-1.0 question; see *Out of scope*.

Re-exported from `erly-trace-blocking`: `Recipe`, `Limits`, `Pattern`,
`PatternScope`, `PatternAction`, `ProcessSelector`, `ProcessFlags`.

### Error type

```text
#[derive(Debug, thiserror::Error)]
pub enum TraceTokioClientError {
    Connect(DistTokioError),
    Adapter(Box<dyn StdError + Send + Sync>),
    BadRpc { call: &'static str, reason: Box<Term> },
    UnexpectedReply { call: &'static str, term: Box<Term> },
    RemoteRefused { call: &'static str, reason: Box<Term> },
    TracePatternRefused { call: &'static str, node: Box<Term>, rpc_error: Box<Term> },
    TracerListen(io::Error),
    TraceStream(TracerError),
    InvalidRecipe(&'static str),
    SpawnNotNegotiated(SpawnNotNegotiated),
    RpcTimeout { call: &'static str },
    NodeDown { call: &'static str },
    ZeroCreation(ZeroCreation),
    DriverGone { call: &'static str },
}
```

`From<DriveError<E>>` is implemented so `AsyncClient<A, TraceTokioClientError>`
can propagate async driver errors.

## Out of scope

- **Node-bound construction** -- deferred to `erly-node-tokio` (Wave 6).
- **Differential oracle** -- not applicable; this is an adapter-crate per ADR 0016 (adapter-crate oracle carve-out).
- **Connection pooling** -- out of domain; compose with `erly-dist-pool-tokio`.
- **TLS transport** -- out of domain.
- **Async `Read` adapter for the tracer stream** -- deferred; `spawn_blocking`
  is sufficient for v0.1 and avoids adding a new async I/O dependency.
  Revisit when a consumer's workload exposes a latency gap.
- **`max_events` / `max_duration` enforcement client-side** -- the blocking
  sibling enforces these via `LimitTracker`; porting that to async requires
  tracking start time and tying it to the `spawn_blocking` future. Deferred
  to a follow-up once a consumer anchors the API shape.
- **`TraceSummary` / `StopReason` type unification with blocking sibling** --
  the two session types have different lifecycles (blocking has `LimitTracker`;
  tokio does not yet), so independently-defined types are the honest shape
  today. Pre-1.0 the shapes may merge; post-1.0 they are a semver concern.

## Definition of done for v0.1

- `TraceTokioClient::connect`, `trace`, `peer`, `close`,
  `rpc_timeout`, `set_rpc_timeout` implemented as documented.
- `TraceTokioSession::next_event` (spawn_blocking-driven TcpStream)
  and `stop` implemented.
- `TraceSummary`, `StopReason`, `TraceTokioClientError` defined.
- `with_adapter` constructor (`#[doc(hidden)]`) for test injection.
- Mock-adapter unit tests: control-plane reply shapes (tracer-setup
  RPCs), `BadRpc` detection, `RemoteRefused`, `UnexpectedReply`,
  and `NodeDown` paths. Test count: 12 (8 inline in `session.rs`,
  4 in `tests/reply_unwrapping.rs`).
- No oracle file per ADR 0016 (adapter-crate oracle carve-out; wire-format
  oracle is `erly-trace-events` / `erly-etf`).
- All five workspace gates green.

## Performance budget

Cold-path "don't be embarrassing". Bottleneck is the network round trip
for setup and the tracer TCP stream bandwidth. Per-event overhead is
dominated by the inherited `erly-tracer-client` / `erly-trace-events`
framing; benchmarks deferred per ADR 0015.

## Test strategy

- **Mock-async-adapter tests** (`session.rs` inline, `tests/reply_unwrapping.rs`):
  drive control-plane RPCs through `MockAsyncAdapter`; exercise
  `BadRpc`, `RemoteRefused`, `UnexpectedReply`, `NodeDown` paths.
- **No oracle file.** Per ADR 0016 (adapter-crate oracle carve-out);
  inherits oracle from `erly-trace-events` and `erly-etf`.
- **No real-OTP integration test at v0.1** for the tokio path; the TCP
  stream runs inside `spawn_blocking` and is covered end-to-end by the
  blocking sibling's integration suite. Deferred until a consumer
  surfaces the need for an async-specific integration scenario.

## Runtime stance

Async (tokio). Layer 5, same-layer edge to `erly-erldist-tokio` per
ADR 0009. No salsa. The tracer data stream runs inside
`tokio::task::spawn_blocking`; the control plane uses `AsyncClient`
from `erly-rpc-tokio`. `Send + 'static` bounds on the adapter generic
are required by `AsyncClient::spawn`.
