# rizer-fprof-live

Status: ready
Release: v0.1
Layer: 5 (depends on `rizer-symbols`, `rizer-etf`,
`rizer-fprof`, `rizer-rpc`, `rizer-erldist-blocking`)
Peer-OTP: 26.0+ (fprof has been in OTP since early releases; the
trace-to-file lifecycle wrapped here -- `trace/1` start/stop,
`profile/0,1` -- has been stable since at least OTP 19; 26.0 is
the minimum supported range per `mise.toml`)

## What this crate is

A typed live wrapper over OTP's fprof trace lifecycle. A tool builder
calls `FprofLive::sample(filename, duration)` to run a controlled
trace window -- start tracing, sleep remotely, stop tracing, profile
the trace file -- in one call. Alternatively the fine-grained controls
(`trace_start`, `trace_stop`, `profile`, `profile_file`) are available
for multi-step or longer profiling passes.

The component pieces already exist in the toolbox:

- `rizer-rpc` builds `rpc:call` envelopes targeting `fprof:trace/1`
  and `fprof:profile/0,1`.
- `rizer-erldist-blocking` carries those envelopes over distribution.
- `rizer-fprof` decodes the trace file produced on the remote node
  into typed `FprofEvent` values (once the file is retrieved).

What this crate adds is the glue: the `sample(filename, duration)` sugar
that drives the full trace-start / sleep / trace-stop / profile sequence
with window-aware timeouts, reply-shape unwrapping, and a connection type
that carries the dist control plane.

This is a lifecycle-flavoured phase-9.5 wrapper per ADR 0017's lifecycle
carve-out: the value-add is lifecycle ownership (trace / profile
orchestration), not a protocol codec split. The crate stays single-crate;
there is no separate sans-io sibling because `rizer-fprof` already owns
the codec.

### The file-on-remote design decision

fprof writes the trace file to the **remote node's local filesystem**.
The live wrapper drives the trace lifecycle and profiles the trace file
in-process on the remote; it does not transfer the file back to the
caller. File retrieval is out-of-domain (operator concern): NFS mounts,
scp, a custom Erlang RPC chunk-reader, or a future
`rizer-file-transfer-trigger` crate are all valid solutions. Once the
file is local, pass it to `rizer_fprof::open` or `rizer_fprof::parse`.

Rationale: fprof's `analyse/0,1` returns `ok` and writes text -- it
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

- A live fprof lifecycle primitive that automates the
  trace-start / workload / trace-stop / profile sequence against a
  remote BEAM node.
- A typed error surface for fprof BIF failures (dist errors,
  unexpected replies, validation failures).
- Clean separation: the trace event decode lives in `rizer-fprof`;
  this crate drives only the remote control plane.

## Scope

### Public API

```text
// ----- connection type -----------------------------------------------

/// Generic over adapter; default is DistConnection.
pub struct FprofLive<A: Adapter = DistConnection> { ... }

impl FprofLive<DistConnection> {
    pub fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, FprofLiveError>;
}

impl<A: Adapter> FprofLive<A> {
    /// Test-only constructor; production code uses connect().
    #[doc(hidden)]
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self;

    pub fn peer(&self) -> &PeerInfo;
    pub fn close(self);

    // ----- fine-grained controls -------------------------------------

    /// fprof:trace([start, {file, Filename}]) -> ok
    pub fn trace_start(&mut self, filename: &str) -> Result<(), FprofLiveError>;

    /// fprof:trace(stop) -> ok
    pub fn trace_stop(&mut self) -> Result<(), FprofLiveError>;

    /// fprof:profile() -> ok  (reads "fprof.trace" on remote)
    pub fn profile(&mut self) -> Result<(), FprofLiveError>;

    /// fprof:profile([{file, Filename}]) -> ok
    pub fn profile_file(&mut self, filename: &str) -> Result<(), FprofLiveError>;

    // ----- sample sugar ----------------------------------------------

    /// trace_start -> sleep(duration) -> trace_stop -> profile_file.
    /// Returns Ok(()) when profiling is complete on the remote.
    /// The trace file remains on the remote node's filesystem.
    pub fn sample(
        &mut self,
        filename: &str,
        duration: Duration,
    ) -> Result<(), FprofLiveError>;
}

// ----- error type ----------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum FprofLiveError {
    Connect(DistBlockingError),
    Adapter(Box<dyn StdError + Send + Sync>),
    UnexpectedReply { call: &'static str, term: Box<Term> },
    Decode(FprofError),          // reserved for callers using rizer-fprof decode
    InvalidFilename(&'static str),
    InvalidWindow(&'static str),
    RpcEncode(RpcEncodeError),
    RpcTimeout { call: &'static str },
    NodeDown  { call: &'static str },
}
```

### Lifecycle shape

```text
// Common pattern (via sample sugar):
live.sample("myapp.trace", Duration::from_millis(500))?;
// -- retrieve myapp.trace from remote node --
let profile = rizer_fprof::open("myapp.trace")?;

// Fine-grained:
live.trace_start("myapp.trace")?;
// ... trigger workload on remote ...
live.trace_stop()?;
live.profile_file("myapp.trace")?;
```

## Out of scope

### Out of domain

- **File transfer.** The trace file lives on the remote node.
  Retrieval (NFS, scp, custom Erlang chunk-reader, future
  `rizer-file-transfer-trigger`) is the operator's concern. Adding a
  side-channel here would couple this crate to OS/network assumptions
  incompatible with the sans-io and single-responsibility principles.
- **`fprof:analyse/0,1`.** Returns `ok` and writes text to a file or
  group leader -- no typed data term is available. The analysis step
  for structured output belongs in `rizer-fprof-analyse` (deferred;
  see `docs/crates/rizer-fprof.md`). For in-process analysis on the
  remote, call `fprof:analyse` directly (not via this crate).
- **`fprof:apply/N`.** Traces a single MFA call synchronously. The
  start/stop with a remote sleep covers the common case without
  introducing the apply-form complexity. A future caller with an
  apply-style workflow can compose `trace_start` + RPC-trigger +
  `trace_stop` directly.
- **Streaming trace events at the live tier.** Would need a different
  abstraction (port driver, long-poll, etc.). Deferred until a
  consumer surfaces with this requirement.
- **Salsa, async.** ADR 0002 / 0003.

### Deferred (with engineering reason)

- **`fprof:start/0` / `fprof:stop/0` server lifecycle.** These start
  and stop the fprof gen_server process itself; `trace/1` and
  `profile/0,1` start it automatically if absent. Wrapping them
  explicitly provides marginal value in v0.1; add them when a consumer
  surfaces that needs explicit server lifecycle control.
- **`trace/1` with `{procs, PidSpec}` option.** Scoped tracing to
  specific PIDs. The current surface traces all processes spawned by
  the remote RPC caller. *Engineering reason:* the caller has no way
  to know remote PIDs without a separate discovery step; building a
  PID-spec API requires a `rizer-symbols::Pid` encoding path. Lands
  when a consumer surfaces with targeted-tracing requirements.
- **`cpu_time` option.** Timestamps in CPU time instead of wallclock.
  Deferred until a consumer surfaces with CPU-time measurement needs.
- **Criterion benchmarks.** Per the deferred-benchmark pattern
  (ADR 0015).

## Definition of done for v0.1

- `FprofLive`, `FprofLiveError` implemented as documented.
- Fine-grained BIFs: `trace_start`, `trace_stop`, `profile`,
  `profile_file`.
- `sample` sugar: trace_start + sleep + trace_stop + profile_file.
- `connect`, `with_adapter` (doc(hidden)), `peer`, `close`.
- Re-exports: `FprofError`, `FprofEvent`, `FprofMfa`, `FprofMfaArgs`,
  `FprofProfile`, `GcKind` (from `rizer-fprof`); `Adapter`, `DFlags`,
  `HandshakeIdentity`, `HandshakeRole`, `PeerInfo`, `ConnectOptions`.
- Four test files: `wire_encoding`, `lifecycle`, `reply_unwrapping`,
  `realotp` (all `#[ignore]`).
- Roadmap row flipped to `ready (v0.1)`.
- `("rizer-fprof-live", 5)` in `crates/xtask/src/main.rs::layer_map`.
- `crates/rizer-fprof-live` in root `Cargo.toml` members.
- All five preflight gates green.

## Trust model

Same as `rizer-cprof-live`. The dist control plane trusts
cookie-authenticated peers. Reply terms from the remote are decoded
defensively: non-ok replies surface as `UnexpectedReply`; the client
never panics on unexpected input from the peer.

## Performance budget

- Workload: occasional profiling sessions (trace window seconds to
  minutes); not a hot path.
- Budget: "don't be embarrassing" -- a profiling session with a 30s
  window completes within 30s + handshake overhead. The heavy work
  (trace file decode, aggregation) is in `rizer-fprof` + the operator's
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
- **Real-OTP tests** (`tests/realotp.rs`): `#[ignore]`; full
  trace -> stop -> profile_file cycle against a live ephemeral OTP
  node; asserts `Ok(())` for both sample and fine-grained paths.

## Open questions

1. **`{procs, PidSpec}` scoped tracing.** Deferred above. Needs a
   `rizer-symbols::Pid` -> ETF encoding path to be useful.
2. **`profile` timeout.** The profiling step reads the trace file;
   for large traces (hundreds of MB) this could take longer than
   `DEFAULT_RPC_TIMEOUT` (30s). For v0.1 the 30s default is
   sufficient for realistic short-window profiling. A caller-supplied
   timeout override is the natural next step if a consumer surfaces
   with very large trace files.
