# erly-trace-tokio

Status: ready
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
tracer data stream is a buffered blocking `std::net::TcpStream` driven
by one persistent `tokio::task::spawn_blocking` reader per session.
The reader feeds a bounded channel, so neither the initial tracer-port
connection nor subsequent reads can stall a Tokio worker, and event
delivery does not allocate a new task for each frame.
`erly-tracer-client` is built on `std::io::Read` and does not require
an async `Read` adapter for v0.1.

The component pieces:

- `erly-trace-blocking` provides the recipe encoders, `Recipe`, `Limits`,
  `Pattern`, `ProcessSelector`, and `ProcessFlags` types.
- `erly-rpc-tokio` drives the control-plane RPC correlation.
- `erly-erldist-tokio` carries the envelopes over distribution.
- `erly-tracer-client` decodes the binary frame stream from the remote
  `dbg` trace port.
- `erly-trace-events` provides the typed `TraceEvent` output.

Receive-enabled recipes install the sender-discriminator receive match
spec for every session. The call is idempotent, and reinstalling is
required because `dbg:stop()` clears send/receive trace patterns before
the next session begins.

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
    /// Constructor for sharing an existing adapter across multiple BIF
    /// families or wiring a non-default transport (TLS, bespoke).
    /// Bypasses connect() when the caller already holds an authenticated
    /// (adapter, rpc, peer_info) triple. Also the entry point tests use
    /// to drive the lifecycle through a recording MockAsyncAdapter.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self;

    // Per-client RPC timeout (default 5 s). Applies to every control-plane RPC.
    pub fn rpc_timeout(&self) -> Duration;
    pub fn set_rpc_timeout(&mut self, timeout: Duration);

    pub fn peer(&self) -> &PeerInfo;
    /// Side-effect-free `erlang:node/0` control-plane check.
    pub async fn probe(&mut self) -> Result<Atom, TraceTokioClientError>;
    pub async fn close(self);

    pub async fn trace(
        &mut self,
        recipe_cfg: &Recipe,
    ) -> Result<TraceTokioSession<'_, A>, TraceTokioClientError>;
}

pub struct TraceTokioSession<'a, A: AsyncAdapter + Send + 'static> { /* private */ }

impl<'a, A: AsyncAdapter + Send + 'static> TraceTokioSession<'a, A> {
    /// Pull the next typed event. Awaits a bounded channel fed by one
    /// persistent blocking reader. Returns `Ok(None)` on clean stop
    /// (`max_events` / `max_duration` reached, remote tracer closed,
    /// or `stop()` called). Cancellation-safe: dropping this future
    /// leaves any queued message and in-flight read intact.
    pub async fn next_event(&mut self) -> Result<Option<TraceEvent>, TraceTokioClientError>;

    /// Stop early. Issues `dbg:stop()` RPC and closes the
    /// tracer-port TCP connection. Returns a `TraceSummary`.
    pub async fn stop(self) -> Result<TraceSummary, TraceTokioClientError>;
}

impl<A: AsyncAdapter + Send + 'static> Drop for TraceTokioSession<'_, A> {
    /// Queue a best-effort `dbg:stop()` cast when explicit
    /// cleanup has not completed.
    fn drop(&mut self);
}

/// Outcome of a [`TraceTokioSession`].
#[derive(Debug, Clone)]
pub struct TraceSummary {
    pub events_seen: u64,
    pub stop_reason: StopReason,
    pub duration: Duration,
}

/// Reason a [`TraceTokioSession`] ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    MaxEvents,
    MaxDuration,
    RemoteClosed,
    UserStop,
    Error,
}
```

Note: `TraceSummary` and `StopReason` are defined independently in
this crate (not re-exported from `erly-trace-blocking`), but expose
the same outcome fields as the blocking sibling. `events_seen` counts
events returned by `next_event`, while `duration` measures wall-clock
time from session creation through cleanup. The session and persistent
reader use same-origin `LimitTracker` instances so queued read-ahead
does not inflate the delivered-event count. Before each blocking read,
the worker tightens the socket timeout to the shorter of the configured
`read_timeout` and remaining `max_duration`; a duration-only limit
therefore also bounds a quiet stream.

### Cancellation safety

`TraceTokioSession::next_event` awaits the receiver side of a bounded
channel. Tokio's channel receive is cancellation-safe, and the persistent
blocking reader owns the socket for the session. If a timeout or
`tokio::select!` branch drops the future, any queued message remains queued
and the socket read continues. The next `next_event` call therefore yields
the same event or error without fabricating `RemoteClosed`.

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
    NodeDown { call: &'static str, reason: ClosedReason },
    ZeroCreation(ZeroCreation),
    DriverGone { call: &'static str },
}
```

`From<DriveError<E>>` is implemented so `AsyncClient<A, TraceTokioClientError>`
can propagate async driver errors. The `NodeDown` variant carries a typed
`ClosedReason` from `erly-rpc-tokio` (the drive loop captures the close
reason). A connection without negotiated spawn capability surfaces as
`SpawnNotNegotiated`; `DriverGone` remains reserved for an async driver task
that ended unexpectedly. `SpawnNotNegotiated` (the `erly-rpc` type the
variant carries) is re-exported at the crate root so callers matching the
variant need not add `erly-rpc` as a direct dependency.

Re-exports from `erly-trace-blocking`: `Recipe`, `Limits`, `Pattern`,
`PatternScope`, `PatternAction`, `ProcessSelector`, `ProcessFlags`.
Re-export from `erly-trace-events`: `TraceEvent` (the typed event the
session yields). Re-exports from `erly-erldist`: `AsyncAdapter`,
`DFlags`, `HandshakeIdentity`, `HandshakeRole`, `PeerInfo`;
`ConnectOptions` from `erly-erldist-tokio`; `ClosedReason` and
`ShutdownResult` from `erly-rpc-tokio` so callers of `close()` /
`NodeDown { reason, .. }` can name the types without a direct
`erly-rpc-tokio` dep.

### Re-exports

Every workspace type this crate's public surface hands a caller is
nameable from the crate root, so nobody needs a second dependency to
spell something they were given (enforced by
`cargo xtask check-reexports`).

- `ConnectOptions`, `DistTokioError` (from `erly-erldist-tokio`) --
  `DistTokioError` is the `Connect` error payload; `ConnectOptions` is a
  `connect` argument.
- `Term` (from `erly-etf`) -- the term type this crate's public signatures
  take and return.
- `Rpc`, `ZeroCreation` (from `erly-rpc`) -- `Rpc` is the `with_adapter`
  argument; `ZeroCreation` is an error-variant payload.
- `Atom`, `NodeName` (from `erly-symbols`) -- the identity types this
  crate's public signatures take and return.
- `TracerError` (from `erly-tracer-client`) -- the `TraceStream` error
  payload.

## Out of scope

### Out of domain

- **Node-bound construction** lives on the host crate
  (`erly-node-tokio`) as `Node::start_trace_tokio` per ADR 0025,
  not on this client. The layer rule prevents this crate (layer
  5) from depending on the node crate (layer 7); the Node-bound
  entry point cannot live here without violating that rule. The
  Node method is shipped for callers that need a real local pid and
  shared peer connection.
- **Differential oracle.** Adapter-crate per ADR 0016
  (adapter-crate oracle carve-out); the wire-format oracle lives
  in `erly-trace-events` and `erly-etf`.
- **Connection pooling.** Compose with `erly-dist-pool-tokio`.
- **TLS transport.** Pass a TLS adapter via `with_adapter` or
  compose at the pool tier.

### Deferred (with engineering reason)

- **Async `Read` adapter for the tracer stream.** One persistent
  `spawn_blocking` task drives the synchronous
  `erly-tracer-client::TracerClient` for the whole session. A native
  async-`Read` rewrite would duplicate the framing logic
  `erly-tracer-client` owns and add an `AsyncRead` dependency to this
  crate. *Engineering reason:* the persistent reader removes per-event
  task allocation while preserving the tested blocking framing
  implementation. A second framing implementation is not justified.

## Definition of done for v0.1

- `TraceTokioClient::connect`, `trace`, `probe`, `peer`, `close`,
  `rpc_timeout`, `set_rpc_timeout` implemented as documented.
- `TraceTokioSession::next_event` and `stop` implemented. One persistent
  blocking reader drives the buffered `TcpStream` and feeds a bounded
  channel. The reader enforces `Limits` (`max_events` /
  `max_duration`) via the shared `LimitTracker`, matching the blocking
  sibling without reading past `max_events`. Dropping an unstopped
  session queues `dbg:stop()` through the async RPC driver.
- `TraceSummary` (delivered events, stop reason, duration),
  `StopReason` (including `MaxEvents` / `MaxDuration`), and
  `TraceTokioClientError` defined.
- `with_adapter` constructor (ADR-0024) for sharing an existing
  adapter across BIF families or wiring a non-default transport.
- Mock-adapter unit tests: control-plane reply shapes (tracer-setup
  RPCs), `BadRpc` detection, `RemoteRefused`, `UnexpectedReply`,
  and `NodeDown` paths, plus persistent-reader streaming, limit
  enforcement, summary metrics, configured socket read timeouts,
  and remaining-duration tightening.
- No oracle file per ADR 0016 (adapter-crate oracle carve-out; wire-format
  oracle is `erly-trace-events` / `erly-etf`).
- All five workspace gates green.

## Performance budget

Cold-path "don't be embarrassing". Bottleneck is the network round trip
for setup and the tracer TCP stream bandwidth. Per-event overhead is
dominated by the inherited `erly-tracer-client` / `erly-trace-events`
framing. The stream is buffered so the 5-byte header and frame body
reads do not each force a socket syscall. One persistent blocking task
serves the session, and a one-event channel bounds read-ahead and
backpressure; the hot path does not allocate or schedule a Tokio task
per event. Benchmarks are deferred per ADR 0015.

## Test strategy

- **Mock-async-adapter tests** (`session.rs` inline, `tests/reply_unwrapping.rs`):
  drive control-plane RPCs through `MockAsyncAdapter`; exercise
  `BadRpc`, `RemoteRefused`, `UnexpectedReply`, `NodeDown` paths,
  including strict validation of OTP's `matched` and `saved` setup
  result items.
- **Limit-enforcement tests** (`session.rs` inline): an expired
  `max_duration` short-circuits before any tracer read, while a silent
  TCP stream verifies that the persistent worker tightens an
  in-progress read to the remaining duration. An in-memory
  `TracerClient` drives several frames through the reader and verifies
  that `max_events` stops before the next frame is consumed. The shared
  `LimitTracker` decision logic itself is unit-tested in
  `erly-trace-blocking`.
- **No oracle file.** Per ADR 0016 (adapter-crate oracle carve-out);
  inherits oracle from `erly-trace-events` and `erly-etf`.
- **No real-OTP integration test at v0.1** for the tokio path; the TCP
  stream uses the synchronous `erly-tracer-client::TracerClient`, and
  that framing path is exercised end-to-end by the blocking sibling's
  integration suite. The tokio-only delta (persistent reader,
  bounded-channel orchestration, cancellation, and the async
  control-plane RPCs) is covered by the unit and mock-async-adapter
  tests above. A tokio-path live-OTP integration test lands if this
  orchestration surfaces a bug the blocking suite cannot catch.

## Runtime stance

Async (tokio). Layer 5, same-layer edge to `erly-erldist-tokio` per
ADR 0009. No salsa. One persistent `tokio::task::spawn_blocking`
reader drives the tracer data stream for each session; the control
plane uses `AsyncClient` from `erly-rpc-tokio`. `Send + 'static`
bounds on the adapter generic are required by `AsyncClient::spawn`.
