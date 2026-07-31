# erly-fprof-blocking

Status: ready
Release: v0.1
Layer: 5 (depends on `erly-symbols`, `erly-etf`,
`erly-fprof`, `erly-rpc`, `erly-erldist-blocking`)
Peer-OTP: 26.0+ (fprof has been in OTP since early releases; the
trace-to-file lifecycle wrapped here (`trace/1` start/stop,
`profile/0,1`) has been stable since at least OTP 19; 26.0 is
the minimum supported range per `mise.toml`)

## What this crate is

A typed blocking wrapper over OTP's fprof trace lifecycle. A tool builder
calls `FprofClient::sample(filename, duration)` to run a controlled
trace window (start tracing, sleep remotely, stop tracing, profile
the trace file) in one call. Alternatively the fine-grained controls
(`trace_start`, `trace_stop`, `profile`, `profile_file`) are available
for multi-step or longer profiling passes, plus explicit server
lifecycle (`start`, `stop`).

The component pieces already exist in the toolbox:

- `erly-rpc` builds `rpc:call` envelopes targeting `fprof:trace/1`
  and `fprof:profile/0,1`.
- `erly-erldist-blocking` carries those envelopes over distribution.
- `erly-fprof` decodes the trace file produced on the remote node
  into typed `FprofEvent` values (once the file is retrieved).

What this crate adds is the glue: the `sample(filename, duration)` sugar
that drives the full trace-start / sleep / trace-stop / profile sequence
with window-aware timeouts, reply-shape unwrapping, and a connection type
that carries the dist control plane.

This is a lifecycle-flavoured live-node wrapper per ADR 0017's lifecycle
carve-out: the value-add is lifecycle ownership (trace / profile
orchestration), not a protocol codec split. The crate stays single-crate;
there is no separate sans-io sibling because `erly-fprof` already owns
the codec.

### The file-on-remote design decision

fprof writes the trace file to the **remote node's local filesystem**.
The blocking wrapper drives the trace lifecycle and profiles the trace file
in-process on the remote; it does not transfer the file back to the
caller. File retrieval is out-of-domain (operator concern): NFS mounts,
scp, a custom Erlang RPC chunk-reader, or a future
`erly-file-transfer-trigger` crate are all valid solutions. Once the
file is local, pass it to `erly_fprof::open` or `erly_fprof::parse`.

Rationale: fprof's `analyse/0,1` returns `ok` and writes text; it
does NOT return a typed data term. There is no OTP BIF that returns the
trace event stream over RPC. Adding a file-transfer side-channel here
would introduce OS/network assumptions incompatible with the sans-io and
single-responsibility principles; the clean split is lifecycle here,
transfer elsewhere.

References:

- `~/github/erlang/otp/lib/tools/src/fprof.erl`:
  - `trace/1` start form (line 896): options list with `start` + `{file, F}`.
  - `trace/1` stop form  (line 882): atom `stop`.
  - `profile/0`          (line 958): profiles `fprof.trace` on remote.
  - `profile/1` with `{file, F}` (line 1056): profiles named trace file.

Tool builders reach for this crate when they need:

- A blocking fprof lifecycle primitive that automates the
  trace-start / workload / trace-stop / profile sequence against a
  remote BEAM node.
- A typed error surface for fprof BIF failures (dist errors,
  unexpected replies, validation failures).
- Clean separation: the trace event decode lives in `erly-fprof`;
  this crate drives only the remote control plane.

## Scope

### Public API

```text
// ----- process scope type --------------------------------------------

pub enum FprofProcs {
    CallerSpawned,   // fprof default: remote RPC worker + its spawned children
    All,             // all processes on the node (most useful for cross-process profiling)
    Existing,        // only processes alive at trace start
    New,             // only processes spawned after trace starts
    Listed(Vec<Pid>), // a specific set of remote pids
}

// ----- connection type -----------------------------------------------

/// Generic over adapter; default is DistConnection.
pub struct FprofClient<A: Adapter = DistConnection> { ... }

impl FprofClient<DistConnection> {
    // Standalone constructor per ADR 0022 (fabricated self_pid).
    pub fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, FprofClientError>;

    // Node-bound construction lives on the host crate per ADR 0025:
    // see `Node::start_fprof_blocking` in `erly-node-blocking`. It borrows a
    // real local pid from the Node's ProcessRegistry, wires this
    // client to the Node-owned adapter, and returns
    // `(FprofClient, Pid)`. The entry point cannot live on
    // `FprofClient` itself without violating the layer rule
    // (erly-node-blocking is layer 7, this crate is layer 5).
}

impl<A: Adapter> FprofClient<A> {
    // ADR-0024 constructor for sharing an existing adapter across
    // multiple BIF families or wiring a non-default transport (TLS,
    // bespoke). Bypasses connect; useful for multi-family wrappers.
    // Also the entry point tests use with MockAdapter.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self;

    // Per-client RPC timeout (default 5 s). Applies to every BIF method.
    pub fn rpc_timeout(&self) -> Duration;
    pub fn set_rpc_timeout(&mut self, timeout: Duration);

    // Connectivity probe: sends erlang:node/0 as a zero-side-effect
    // liveness round-trip and returns the peer's node atom on
    // success. The group-leader bootstrap (erlang:whereis(user)) is
    // internal to connect and not exposed by probe.
    pub fn probe(&mut self) -> Result<Atom, FprofClientError>;

    pub fn peer(&self) -> &PeerInfo;
    pub fn close(self);

    // ----- server lifecycle ------------------------------------------

    /// fprof:start() -> {ok, Pid} | {error, {already_started, Pid}}
    /// Both arms are success; the outcome records which fired.
    pub fn start(&mut self) -> Result<FprofStartOutcome, FprofClientError>;

    /// fprof:stop() -> ok  (stops the server, clears its raw profile data)
    pub fn stop(&mut self) -> Result<(), FprofClientError>;

    // ----- fine-grained controls -------------------------------------

    /// fprof:trace([start, {file, Filename}, {procs, PidSpec} [, cpu_time]]) -> ok
    /// cpu_time = true selects CPU-time timestamps (only reliable on a
    /// single-scheduler node); false uses the default wallclock time.
    pub fn trace_start(
        &mut self,
        filename: &str,
        procs: &FprofProcs,
        cpu_time: bool,
    ) -> Result<(), FprofClientError>;

    /// fprof:trace(stop) -> ok
    pub fn trace_stop(&mut self) -> Result<(), FprofClientError>;

    /// fprof:profile() -> ok  (reads "fprof.trace" on remote)
    pub fn profile(&mut self) -> Result<(), FprofClientError>;

    /// fprof:profile([{file, Filename}]) -> ok
    pub fn profile_file(&mut self, filename: &str) -> Result<(), FprofClientError>;

    // ----- sample sugar ----------------------------------------------

    /// trace_start -> sleep(duration) -> trace_stop -> profile_file.
    /// Returns Ok(()) when profiling is complete on the remote.
    /// The trace file remains on the remote node's filesystem.
    ///
    /// Error semantics: if `trace_start` succeeds and a later step
    /// fails, `trace_stop` is always attempted before returning. If
    /// both the sleep and the trailing stop fail, the sleep error is
    /// returned and the stop error is dropped; the remote node may
    /// therefore have residual `call_count` breakpoints set. Callers
    /// that need to guarantee cleanup on a degraded connection should
    /// reissue `trace_stop` explicitly, or pair with `erly-anchor`
    /// (see Composition).
    pub fn sample(
        &mut self,
        filename: &str,
        procs: &FprofProcs,
        duration: Duration,
    ) -> Result<(), FprofClientError>;
}

// ----- start/0 outcome -----------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FprofStartOutcome {
    Started(Box<Pid>),        // {ok, Pid}: freshly spawned + registered
    AlreadyStarted(Box<Pid>), // {error, {already_started, Pid}}: no-op
}
// accessors: pid() -> &Pid, is_started() -> bool

// ----- error type ----------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FprofServerIdentity {
    Pid(Box<Pid>),    // {'EXIT', Pid, Reason}: server died mid-call
    NotRegistered,    // {'EXIT', fprof_server, noproc}: server never registered
}

#[derive(Debug, thiserror::Error)]
pub enum FprofClientError {
    Connect(DistBlockingError),
    Adapter(Box<dyn StdError + Send + Sync>),
    BadRpc { call: &'static str, reason: Box<Term> },
    OperationFailed { call: &'static str, reason: Box<Term> },
    ServerDown { server: FprofServerIdentity, reason: Box<Term> },
    UnexpectedReply { call: &'static str, term: Box<Term> },
    Decode(FprofError),          // reserved for callers using erly-fprof decode
    InvalidFilename(&'static str),
    InvalidWindow(&'static str),
    SpawnNotNegotiated(SpawnNotNegotiated),
    RpcTimeout { call: &'static str },
    NodeDown  { call: &'static str },
    ZeroCreation(ZeroCreation),
}
```

### Lifecycle shape

```text
// Common pattern (via sample sugar):
live.sample("myapp.trace", &FprofProcs::All, Duration::from_millis(500))?;
// -- retrieve myapp.trace from remote node --
let profile = erly_fprof::open("myapp.trace")?;

// Fine-grained (wallclock timestamps):
live.trace_start("myapp.trace", &FprofProcs::All, false)?;
// ... trigger workload on remote ...
live.trace_stop()?;
live.profile_file("myapp.trace")?;

// Server lifecycle (optional; trace/profile auto-start the server):
let outcome = live.start()?;          // {ok, Pid} | {already_started, Pid}
// ... profiling session ...
live.stop()?;                         // clears the server's raw profile data
```

### Identity sources

Per ADR 0022, every client-style crate that synthesises caller
identity exposes two constructors: one for the **standalone**
shape (no `erly-node-blocking` present; identity is fabricated) and one
for the **Node-bound** shape (a hosting `erly-node-blocking`'s
`ProcessRegistry` is the source of truth for the local pid).

- **Standalone** (`FprofClient::connect`). Synthesises a
  fabricated `self_pid` against the supplied `HandshakeIdentity`.
  The pid is never registered with any peer, serves only as the
  originator-slot value the wire format demands, and inherits
  the `block_call` Gleader divergence (see `docs/by-design.md`).
  Mode-A initiator-only callers with no `erly-node-blocking` use this
  path. This is the only constructor shipping today.

- **Node-bound** (`Node::start_fprof_blocking`, **shipped**; hosted
  on `erly-node-blocking` per ADR 0025). When a
  caller is running a `erly_node_blocking::Node`, the Node-bound
  constructor borrows a real local pid from the Node's
  `ProcessRegistry`, binds this client to it, and returns the
  pid to the caller so they can `recv` on the mailbox.
  Reply routing lands in a real mailbox; `group_leader:
  self_pid` becomes meaningful (IO arrives as messages, not
  silent drops); peer-side `process_info(Pid, ...)` sees a
  real live pid.

Both constructors share the rest of the public surface (sample,
start / stop, trace_start / trace_stop / profile / profile_file,
peer, close); state-machine logic does not branch on which
constructor was used.

## Out of scope

### Out of domain

- **File transfer.** The trace file lives on the remote node.
  Retrieval (NFS, scp, custom Erlang chunk-reader, future
  `erly-file-transfer-trigger`) is the operator's concern. Adding a
  side-channel here would couple this crate to OS/network assumptions
  incompatible with the sans-io and single-responsibility principles.
- **`fprof:analyse/0,1`.** Returns `ok` and writes text to a file or
  group leader: no typed data term is available. Typed analysis lives
  in `erly-fprof` (`FprofAnalysis::compute`), run on the retrieved
  trace file; the remote-side `fprof:analyse` text dump is not useful
  for a typed tool. For in-process text analysis on the remote, call
  `fprof:analyse` directly (not via this crate).
- **`fprof:apply/N`.** Traces a single MFA call synchronously. The
  existing primitives cover the same workflow: `trace_start(file,
  FprofProcs::All)` followed by a caller-chosen RPC trigger and
  `trace_stop` produces an equivalent trace, because `{procs, all}`
  traces every process including the one the RPC runs in. Wrapping
  `apply/N` as a one-call sugar would not add capability the
  composition lacks.
- **Streaming trace events (async tier).** A different abstraction
  (port driver, long-poll, etc.); not the request-response RPC shape
  this crate wraps. Belongs in a streaming-focused crate if it lands.
- **Salsa, async.** ADR 0002 / 0003.

### Known gaps (in-domain, not yet implemented)

None. The `fprof:start/0` / `fprof:stop/0` server lifecycle and the
`cpu_time` option on `trace_start` shipped: `start/0` returns a typed
[`FprofStartOutcome`] (`{ok, Pid}` vs `{error, {already_started, Pid}}`),
`stop/0` clears the server's raw profile data between sessions, and
`trace_start(_, _, cpu_time)` appends the bare `cpu_time` atom to the
`trace/1` options list for CPU-time timestamps. This closes the
completeness asymmetry with the `erly-eprof-blocking` sibling's
`start/0` / `stop/0` pair.

### Deferred (with engineering reason)

- **`fprof:stop/1` with an explicit reason (`stop(kill)` and
  `stop(Reason)`).** `stop/0` (= `stop(normal)`) is the common case and
  the eprof-symmetry driver. `stop(kill)` bluntly kills the server and
  `stop(Reason)` sets a custom exit reason (`fprof.erl` lines 1507-1520);
  neither adds capability a tool builder needs over the graceful `stop/0`,
  and modelling an arbitrary caller-supplied reason term widens the
  surface without a caller. Revisit if a caller needs a hard kill of a
  wedged server.
- **`{cpu_time, false}` / `{verbose, _}` tuple option forms.** The
  encoder emits the bare `cpu_time` atom (fprof's documented alias for
  `{cpu_time, true}`); wallclock is the `cpu_time = false` default, which
  emits no option. The tuple forms carry no capability the bool already
  covers.
- **Criterion benchmarks.** Per the deferred-benchmark pattern
  (ADR 0015).

## Definition of done for v0.1

- Re-exports: `DecodeError`, `Term` (from `erly-etf`);
  `SpawnNotNegotiated`, `ZeroCreation` (from `erly-rpc`).
  `Rpc` (from `erly-rpc`); `NodeName` (from `erly-symbols`);
  `DistBlockingError`, `DistConnection` (from `erly-erldist-blocking`,
  the default adapter and the error `Connect` carries).
- `FprofClient`, `FprofClientError`, `FprofProcs`, `FprofStartOutcome`
  implemented as documented.
- Server lifecycle: `start` (typed `FprofStartOutcome`), `stop`.
- Fine-grained BIFs: `trace_start(filename, procs, cpu_time)`,
  `trace_stop`, `profile`, `profile_file`.
- `sample` sugar: `trace_start(filename, procs, false)` + sleep +
  `trace_stop` + `profile_file`.
- `connect`, `with_adapter` (ADR-0024), `peer`, `close`.
- Re-exports: `FprofError`, `FprofEvent`, `Mfa`, `FprofMfaArgs`,
  `FprofProfile`, `GcKind` (from `erly-fprof`); `Adapter`, `DFlags`,
  `HandshakeIdentity`, `HandshakeRole`, `PeerInfo`, `ConnectOptions`;
  `Atom`, `Pid` (from `erly-symbols`); `FprofProcs`, `FprofStartOutcome`.
- Four test files: `wire_encoding`, `lifecycle`, `reply_unwrapping`
  (all run without `#[ignore]`); `realotp` (`OtpFixture` self-skip
  when `epmd`/`erl` are absent; the `fprof:profile/1` io:format hang
  was resolved by the gleader bootstrap fix, see Open question 5).
- Roadmap row flipped to `ready (v0.1)`.
- `("erly-fprof-blocking", 5)` in `crates/xtask/src/main.rs::layer_map`.
- `crates/erly-fprof-blocking` in root `Cargo.toml` members.
- All five preflight gates green.

## Trust model

Same as `erly-cprof-blocking`. The dist control plane trusts
cookie-authenticated peers. Reply terms from the remote are decoded
defensively: non-ok replies surface as `UnexpectedReply`; the client
never panics on unexpected input from the peer.

## Performance budget

- Workload: occasional profiling sessions (trace window seconds to
  minutes); not a hot path.
- Budget: "don't be embarrassing": a profiling session with a 30s
  window completes within 30s + handshake overhead. The heavy work
  (trace file decode, aggregation) is in `erly-fprof` + the operator's
  post-retrieval pipeline, not here.
- Benchmarks deferred per ADR 0015.

## Test strategy

- **Wire encoding tests** (`tests/wire_encoding.rs`): assert the ETF
  argument encoding for all BIF calls matches what fprof.erl expects.
  Includes charlist encoding of filenames.
- **Lifecycle tests** (`tests/lifecycle.rs`): mock-adapter sequencing
  tests for the start/stop/profile and sample flows; failure
  propagation; guard rails for empty filename and zero duration.
- **Reply-unwrapping tests** (`tests/reply_unwrapping.rs`): all ok /
  non-ok reply paths; connection remains usable after error.
- **Real-OTP tests** (`tests/realotp.rs`): `OtpFixture` self-skip
  when `epmd`/`erl` are absent; full trace -> stop -> profile_file
  cycle against a live ephemeral OTP node; asserts `Ok(())` for
  both sample and fine-grained paths.
- **No oracle file.** Per ADR 0016 (adapter-crate carve-out): the
  wire-format oracle lives in `erly-fprof` and `erly-etf`. This
  crate threads codec bytes through the dist adapter without
  re-interpreting OTP reply terms.

## Open questions

1. **`profile` timeout.** The profiling step reads the trace file;
   for large traces (hundreds of MB) this could take longer than
   `FPROF_RPC_TIMEOUT` (30s). Callers facing large trace files can
   raise the per-client budget via `set_rpc_timeout` before issuing
   `profile_file`. A per-call override on `profile_file` itself is
   speculative ergonomics; the existing `set_rpc_timeout` mechanism
   covers the workload.

## Notes on design choices

- **File-handling asymmetry with erly-eprof-blocking.** fprof leaves its
  trace file on the remote because fprof traces are unbounded binary streams;
  transferring them inline would couple this crate to OS/network
  assumptions incompatible with the single-responsibility principle.
  erly-eprof-blocking retrieves its log inline because eprof's output is
  bounded text and `file:read_file/1` over RPC is reasonable for the sizes
  involved. The governing rule: when a standard OTP BIF closes the loop
  over RPC with a bounded payload, do it inline; otherwise leave
  retrieval as an operator-tier concern. See
  `docs/crates/erly-eprof-blocking.md` for the eprof-blocking side of this
  contrast.
- **`FprofProcs::CallerSpawned` for backwards-compatible default.**
  When no `{procs, ...}` option is given, fprof traces the remote RPC
  caller process (a rex worker) and its spawned descendants. This is
  fprof's built-in default and is preserved as `CallerSpawned` for
  callers that want explicit backward-compatible behaviour. For most
  tool-builder use cases, `FprofProcs::All` is the correct choice:
  it traces all node processes and avoids the trap of profiling only
  the rex worker.

## Cross-references

Foundation primitives this blocking crate composes with:

- **Adapter trait.** Canonical at `erly-erldist` (sans-io tier, next to
  `DistMessage` / `DistEvent`); concrete impls in
  `erly-erldist-blocking::DistConnection` (plaintext) and
  `erly-erldist-tls-blocking::TlsDistConnection` (TLS). The `A: Adapter`
  generic on `FprofClient` accepts either transport without code change
  at the call site.
- **Cleanup on disconnect (high relevance).** `fprof:trace(start, _)`
  installs call tracing on the remote node and opens an `fprof` server
  process that writes to the trace file. If the caller hard-exits
  mid-trace, both the tracing and the open file handle persist until
  an operator runs `fprof:trace(stop)`. Pair the trace start with
  `erly-anchor` so a remote anchor process trapping EXIT runs
  `fprof:trace(stop)` when the dist channel drops. `sample()` already
  wraps the stop in its drop path for graceful exits; anchor closes
  the kill-9 gap.
- **Multi-peer.** Drive multiple `FprofClient` instances from a
  `erly-dist-pool-blocking::Pool` for cluster-wide fprof trace passes.
- **Discovery + fan-out.** `erly-cluster-strategy` for peer discovery;
  `erly-cluster-fanout` for "trace every cluster member during this
  window." File retrieval is still per-peer (out-of-domain) but the
  driver side fans out naturally.
- **Connection health.** `DistConnection::health_check` / `stats` /
  `lifecycle_events()` for observability around long-running fprof
  passes (fprof traces can run for minutes).
- **Backpressure.** `DistConnection::send_blocking` for OTP-faithful
  sender suspension when the dist port is busy. The fprof trace file
  is written remote-side, so it does not pressure the dist channel
  during the trace window; only the start / stop / profile RPCs do.
