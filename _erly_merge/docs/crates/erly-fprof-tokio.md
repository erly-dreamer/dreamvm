# erly-fprof-tokio

Status: ready
Release: v0.1
Layer: 5 (depends on `erly-symbols`, `erly-etf`,
`erly-fprof`, `erly-fprof-blocking`, `erly-rpc`,
`erly-rpc-tokio`, `erly-erldist`, `erly-erldist-tokio`)
Peer-OTP: 19.0+ (fprof BIF surface has been stable since at least
OTP 19; default range per `docs/stewardship/peer-otp-range.md`)

## What this crate is

The async tokio client for OTP's fprof trace lifecycle. A tool builder
calls `FprofTokioClient::sample(filename, procs, duration).await` to run
a controlled trace window (start tracing, sleep remotely, stop tracing,
profile the trace file) in one async call; or uses the fine-grained
`trace_start` / `trace_stop` / `profile_file` controls for multi-step
profiling passes, plus explicit server lifecycle (`start`, `stop`).

The async counterpart of `erly-fprof-blocking`. Wire encoding is shared
via `erly-fprof-blocking::_internals`; only the drive loop differs
(`AsyncClient` from `erly-rpc-tokio` instead of `BlockingClient`).

## Gleader bootstrap

`FprofTokioClient::connect` bootstraps the default group leader before
spawning the `AsyncClient` driver task: `erlang:whereis(user)` is issued
directly against the raw async adapter using the `Rpc` state machine's
`call` / `on_event` / `poll` methods, and the returned pid is installed
via `Rpc::set_default_gleader`. Once the gleader is set, `AsyncClient`
is spawned with the pre-configured `Rpc`.

This is mandatory: fprof's `profile/N` and `analyse/N` capture
`group_leader()` at request-build time and store it on the `#profile{}`
record. Without a real group leader, the remote IO calls block forever
on a dead synthesised pid. See `erly-fprof-blocking::FprofClient::connect`
for the full OTP-source rationale.

The component pieces:

- `erly-fprof-blocking` provides the wire encoders and `FprofProcs`.
- `erly-rpc-tokio` drives the RPC correlation via `AsyncClient<A, E>`.
- `erly-erldist-tokio` carries the envelopes over distribution.
- `erly-fprof` decodes locally-retrieved trace files (retrieval is
  out-of-domain; see blocking sibling's scope doc).

References:

- `~/github/erlang/otp/lib/tools/src/fprof.erl`:
  `trace/1` (line 882), `profile/0` (line 958), `profile/1` (line 1056).
- `~/github/erlang/otp/lib/kernel/src/rpc.erl:173-200`
  (rex worker `set_group_leader`), `fprof.erl:1259`, `fprof.erl:3148`.

## In scope

```text
pub const DEFAULT_TRACE_FILE: &str = "fprof.trace";
pub const FPROF_RPC_TIMEOUT: Duration = Duration::from_secs(30);

/// Generic over adapter; default is erly_erldist_tokio::DistConnection.
pub struct FprofTokioClient<A: AsyncAdapter + Send + 'static> { ... }

impl FprofTokioClient<erly_erldist_tokio::DistConnection> {
    // Standalone constructor per ADR 0022 (fabricated self_pid).
    pub async fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, FprofTokioClientError>;
}

impl<A: AsyncAdapter + Send + 'static> FprofTokioClient<A> {
    /// ADR-0024 constructor for sharing an existing adapter across
    /// multiple BIF families or wiring a non-default transport (TLS,
    /// bespoke). Bypasses connect() when the caller already holds an
    /// authenticated (adapter, rpc, peer_info) triple. Also the entry
    /// point tests use to drive the lifecycle through a recording
    /// MockAsyncAdapter. Gleader bootstrap intentionally skipped --
    /// ADR-0024 callers handle bootstrap once at connect time.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self;

    // Per-client RPC timeout (default 30 s). Applies to every BIF method.
    pub fn rpc_timeout(&self) -> Duration;
    pub fn set_rpc_timeout(&mut self, timeout: Duration);

    pub fn peer(&self) -> &PeerInfo;
    pub async fn close(self) -> ShutdownResult;

    // ----- server lifecycle ------------------------------------------

    // fprof:start() -> {ok, Pid} | {error, {already_started, Pid}}
    pub async fn start(&self) -> Result<FprofStartOutcome, FprofTokioClientError>;

    // fprof:stop() -> ok  (stops the server, clears its raw profile data)
    pub async fn stop(&self) -> Result<(), FprofTokioClientError>;

    // ----- fine-grained controls -------------------------------------

    // cpu_time = true selects CPU-time timestamps; false = wallclock.
    pub async fn trace_start(
        &self,
        filename: &str,
        procs: &FprofProcs,
        cpu_time: bool,
    ) -> Result<(), FprofTokioClientError>;

    pub async fn trace_stop(&self) -> Result<(), FprofTokioClientError>;

    pub async fn profile(&self) -> Result<(), FprofTokioClientError>;

    pub async fn profile_file(&self, filename: &str) -> Result<(), FprofTokioClientError>;

    // ----- sample sugar ----------------------------------------------

    pub async fn sample(
        &self,
        filename: &str,
        procs: &FprofProcs,
        duration: Duration,
    ) -> Result<(), FprofTokioClientError>;
}

// ----- start/0 outcome -----------------------------------------------

// Re-exported from erly-fprof-blocking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FprofStartOutcome {
    Started(Box<Pid>),        // {ok, Pid}
    AlreadyStarted(Box<Pid>), // {error, {already_started, Pid}}
}

// ----- error type ----------------------------------------------------

// Re-exported from erly-fprof-blocking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FprofServerIdentity {
    Pid(Box<Pid>),    // {'EXIT', Pid, Reason}: server died mid-call
    NotRegistered,    // {'EXIT', fprof_server, noproc}: server never registered
}

#[derive(Debug, thiserror::Error)]
pub enum FprofTokioClientError {
    Connect(DistTokioError),
    Adapter(Box<dyn StdError + Send + Sync>),
    BadRpc { call: &'static str, reason: Box<Term> },
    OperationFailed { call: &'static str, reason: Box<Term> },
    ServerDown { server: FprofServerIdentity, reason: Box<Term> },
    UnexpectedReply { call: &'static str, term: Box<Term> },
    Decode(FprofError),
    InvalidFilename(&'static str),
    InvalidWindow(&'static str),
    SpawnNotNegotiated(SpawnNotNegotiated),
    RpcTimeout { call: &'static str },
    NodeDown  { call: &'static str },
    ZeroCreation(ZeroCreation),
    DriverGone { call: &'static str },   // async-tier only: driver task exited unexpectedly
}
```

`DEFAULT_TRACE_FILE` matches `?TRACE_FILE` in `fprof.erl`. `FPROF_RPC_TIMEOUT`
is 30 s (not 5 s); the longer budget covers the profile step, which reads
potentially large trace files on the remote. For `sample`, the sleep leg uses
`FPROF_RPC_TIMEOUT + duration` (window-aware timeout). The `with_adapter`
constructor sets the same 30 s fprof timeout as `connect`; callers can still
override it with `set_rpc_timeout`.

`DriverGone` is the async-only variant: the async driver task exited
unexpectedly while the call was in flight. Not present on the blocking sibling.

Re-exports: `FprofError`, `FprofEvent`, `Mfa`, `FprofMfaArgs`,
`FprofProfile`, `GcKind` (from `erly-fprof`); `AsyncAdapter`, `DFlags`,
`HandshakeIdentity`, `HandshakeRole`, `PeerInfo` (from `erly-erldist`);
`ConnectOptions` (from `erly-erldist-tokio`); `Atom`, `Pid` (from
`erly-symbols`); `ClosedReason`, `ShutdownResult` (from
`erly-rpc-tokio`); `FprofProcs`, `FprofServerIdentity`,
`FprofStartOutcome` (from `erly-fprof-blocking`).

Connect-time gleader bootstrap runs as a single async RPC against the raw
adapter before `AsyncClient::spawn`; the drive loop polls `rpc.poll(pending_id)`
until the reply arrives. Bounded by `FPROF_RPC_TIMEOUT`; returns
`RpcTimeout` on elapse.

## Out of scope

### Out of domain

- **Node-bound construction.** The node-bound entry point lives on the
  host crate per ADR 0025 (the layer rule forbids it here: this crate
  is layer 5, `erly-node-tokio` is layer 7). The shipped entry point is
  `erly_node_tokio::Node::start_fprof_tokio`.
- **Differential oracle.** Not applicable; this is an adapter crate
  per ADR 0016. The wire-format oracle lives in `erly-fprof` and
  `erly-etf`.
- **Connection pooling.** Compose with `erly-dist-pool-tokio`.
- **TLS transport.** The `A: AsyncAdapter` generic accepts a TLS
  adapter without code change at the call site; the TLS adapter impl
  itself lives in `erly-erldist-tls-tokio`.
- **Trace file transfer.** Retrieval is the operator's concern; same
  boundary as the blocking sibling (NFS, scp, etc.).
- **Salsa, async runtime other than tokio.** ADR 0002 / 0003.

### Known gaps (in-domain, not yet implemented)

The wire surface is shared with `erly-fprof-blocking` via `_internals`,
so this crate tracks the blocking sibling's encoders in lock-step.

None. The shared `_internals` wire surface gained `encode_start_call`,
`encode_stop_call`, and the `cpu_time` parameter on
`encode_trace_start_call`, so `start` (typed `FprofStartOutcome`),
`stop`, and `trace_start(_, _, cpu_time)` are exposed here in lock-step
with the blocking sibling. This closes the completeness asymmetry with
`erly-eprof-tokio`'s `start/0` / `stop/0` pair.

### Deferred (with engineering reason)

- **`fprof:stop/1` with an explicit reason.** Same reasoning as the
  blocking sibling: `stop/0` (= `stop(normal)`) is the eprof-symmetry
  case; `stop(kill)` / `stop(Reason)` add no capability a tool builder
  needs over graceful `stop/0`.
- **Criterion benchmarks.** Per the deferred-benchmark pattern
  (ADR 0015).

## Definition of done for v0.1

- Re-exports: `DecodeError`, `Term` (from `erly-etf`);
  `SpawnNotNegotiated`, `ZeroCreation` (from `erly-rpc`).
  `Rpc` (from `erly-rpc`); `NodeName` (from `erly-symbols`);
  `DistTokioError` (from `erly-erldist-tokio`, carried by `Connect`).
- `FprofTokioClient`, `FprofTokioClientError`, `FprofProcs` (re-export),
  `FprofStartOutcome` (re-export) implemented as documented.
- Server lifecycle: `start` (typed `FprofStartOutcome`), `stop`.
- Fine-grained BIFs: `trace_start(filename, procs, cpu_time)`,
  `trace_stop`, `profile`, `profile_file`.
- `sample` sugar: `trace_start(filename, procs, false)` + sleep +
  `trace_stop` + `profile_file`.
- `connect` (gleader bootstrap + `AsyncClient::spawn`), `with_adapter`
  (ADR-0024), `peer`, `close`, `probe`.
- Async receiver shape: read/query methods, including `probe`, take `&self`
  and await the shared async driver; timeout configuration remains `&mut self`
  to match the workspace `AsyncClient` convention.
- `DEFAULT_TRACE_FILE` and `FPROF_RPC_TIMEOUT` constants exported.
- Re-exports listed above present.
- Test files `tests/bootstrap_timeout.rs` and
  `tests/reply_unwrapping.rs` present and passing, all without `#[ignore]`.
  Inline error unit tests in `error.rs`.
- `("erly-fprof-tokio", 5)` in `crates/xtask/src/main.rs::layer_map`.
- `crates/erly-fprof-tokio` in root `Cargo.toml` members.
- All five preflight gates green.

## Trust model

Same as `erly-fprof-blocking`. Cookie-authenticated peer; reply terms decoded
defensively; non-ok replies surface as typed errors; client never panics on
unexpected input from the peer.

## Performance budget

Cold-path "don't be embarrassing". Bottleneck is the network round trip
plus the trace window duration. Benchmarks deferred per ADR 0015.

## Test strategy

- **Bootstrap-timeout test** (`tests/bootstrap_timeout.rs`): asserts
  that the gleader bootstrap returns `RpcTimeout` within its bound when
  the peer never replies, rather than hanging `connect` forever.
- **Reply-unwrapping tests** (`tests/reply_unwrapping.rs`): all ok /
  non-ok reply paths; `BadRpc`, `OperationFailed`, `InvalidFilename`,
  `InvalidWindow`, `NodeDown`; `sample` happy flow and guard-rails.
  Mirrors the blocking sibling's `reply_unwrapping.rs` with async shapes.
- **Inline error unit tests** (`src/error.rs`): display contract for all
  error variants; `From<DriveError>` and `From<SpawnNotNegotiated>` impls.

## Runtime stance

Async (tokio). Layer 5, same-layer DAG over `erly-erldist-tokio` per
ADR 0009. No salsa. `Send + 'static` bounds on the adapter generic are
required by `AsyncClient::spawn`.
