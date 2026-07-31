# erly-cprof-tokio

Status: ready
Release: v0.1
Layer: 5 (depends on `erly-symbols`, `erly-etf`,
`erly-cprof`, `erly-cprof-blocking`, `erly-rpc`,
`erly-rpc-tokio`, `erly-erldist`, `erly-erldist-tokio`)
Peer-OTP: 19.0+ (cprof BIF surface has been stable since at
least OTP 19; default range per
`docs/stewardship/peer-otp-range.md`)

## What this crate is

The async tokio client for OTP's call-count profiling API. A tool builder
calls `CprofTokioClient::sample(scope, duration).await` to run a controlled
measurement window -- start breakpoints, sleep remotely, analyse, stop --
and get back a `CprofAnalysis` value. Alternatively, the fine-grained
controls (`start`, `pause`, `analyse`, `stop`, `restart`) are available
for longer profiling passes.

The async counterpart of `erly-cprof-blocking`. Wire encoding is shared
via `erly-cprof-blocking::_internals`; only the drive loop differs
(`AsyncClient` from `erly-rpc-tokio` instead of `BlockingClient`).

The component pieces:

- `erly-cprof-blocking` provides the wire encoders and `CprofScope`.
- `erly-rpc-tokio` drives the RPC correlation via `AsyncClient<A, E>`.
- `erly-erldist-tokio` carries the envelopes over distribution.
- `erly-cprof` decodes the `analyse/*` reply ETF into typed `CprofAnalysis`.

This crate is the tokio client half of the `erly-cprof` capability triplet
(ADR 0029). The sans-io codec is `erly-cprof`; the blocking sibling is
`erly-cprof-blocking`. All three share the same wire shape and method names.

See `docs/stewardship/capability-family-shape.md` for the cross-crate shape
conventions.

References:

- `~/github/erlang/otp/lib/tools/src/cprof.erl`:
  `start/0` (line 72), `start/1` (line 90), `start/2` (line 102),
  `start/3` (line 119), `stop/0` (line 133), `stop/1` (line 150),
  `stop/2` (line 162), `stop/3` (line 180), `restart/0` (line 187),
  `restart/1` (line 205), `restart/2` (line 217), `restart/3` (line 236),
  `pause/0` (line 249), `pause/1` (line 266), `pause/2` (line 278),
  `pause/3` (line 296), `analyse/0` (line 310), `analyse/1` (line 333),
  `analyse/2` (line 373).

## In scope

### Crate-wide shape

```text
pub struct CprofTokioClient<A: AsyncAdapter + Send + 'static> { /* private */ }

impl CprofTokioClient<erly_erldist_tokio::DistConnection> {
    // Standalone constructor per ADR 0022 (fabricated self_pid).
    pub async fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, CprofTokioClientError>;
}

impl<A: AsyncAdapter + Send + 'static> CprofTokioClient<A> {
    /// ADR-0024 constructor for sharing an existing adapter across
    /// multiple BIF families or wiring a non-default transport (TLS,
    /// bespoke). Bypasses `connect` when the caller already holds an
    /// authenticated `(adapter, rpc, peer_info)` triple. Also the entry
    /// point tests use to drive the lifecycle through a recording
    /// `MockAsyncAdapter`.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self;

    // Per-client RPC timeout (default 5 s). Applies to every BIF method
    // and the non-sleep legs of sample.
    pub fn rpc_timeout(&self) -> Duration;
    pub fn set_rpc_timeout(&mut self, timeout: Duration);

    pub fn peer(&self) -> &PeerInfo;
    pub async fn close(self);

    // Sugar: start -> sleep -> analyse -> stop.
    pub async fn sample(
        &self,
        scope: &CprofScope,
        duration: Duration,
    ) -> Result<CprofAnalysis, CprofTokioClientError>;

    // Fine-grained controls.
    pub async fn start(&self, scope: &CprofScope) -> Result<u64, CprofTokioClientError>;
    pub async fn pause(&self, scope: &CprofScope) -> Result<u64, CprofTokioClientError>;
    pub async fn analyse(&self) -> Result<CprofAnalysis, CprofTokioClientError>;
    pub async fn analyse_limit(&self, limit: u32) -> Result<CprofAnalysis, CprofTokioClientError>;
    pub async fn analyse_module(
        &self,
        module: &Atom,
        limit: u32,
    ) -> Result<CprofAnalysis, CprofTokioClientError>;
    pub async fn stop(&self) -> Result<u64, CprofTokioClientError>;
    pub async fn stop_scoped(&self, scope: &CprofScope) -> Result<u64, CprofTokioClientError>;
    pub async fn restart(&self) -> Result<u64, CprofTokioClientError>;
    pub async fn restart_scoped(&self, scope: &CprofScope) -> Result<u64, CprofTokioClientError>;
}
```

`CprofScope` and `WireEncodeError` are re-exported from `erly-cprof-blocking`.
`CprofAnalysis`, `CprofError`, `CprofFunction`, `CprofModule` are
re-exported from `erly-cprof`. `DFlags`, `HandshakeIdentity`, `HandshakeRole`,
`PeerInfo` are re-exported from `erly-erldist`. `ConnectOptions` is
re-exported from `erly-erldist-tokio`. `DecodeError` and `Term` are
re-exported from `erly-etf`, `SpawnNotNegotiated` and `ZeroCreation`
from `erly-rpc`, and `Atom` and `Mfa` from `erly-symbols`, so callers
pattern-matching the error variants and analysis fields need no direct
dependency on those crates.

Note: all BIF methods take `&self` (not `&mut self`) because the async
driver task owns the adapter; the client is a handle, not a state machine
with mutable per-call state.

### Error type

```text
#[derive(Debug, thiserror::Error)]
pub enum CprofTokioClientError {
    Connect(erly_erldist_tokio::DistTokioError),
    Adapter(Box<dyn StdError + Send + Sync>),
    BadRpc { call: &'static str, reason: Box<Term> },
    UnexpectedReply { call: &'static str, term: Box<Term> },
    Decode { call: &'static str, source: CprofError },
    InvalidWindow(&'static str),
    SpawnNotNegotiated(SpawnNotNegotiated),
    WireEncode(WireEncodeError),
    RpcTimeout { call: &'static str },
    NodeDown { call: &'static str, reason: ClosedReason },
    ZeroCreation(ZeroCreation),
    DriverGone { call: &'static str },
}
```

`From<DriveError<E>>` implemented (maps Timeout -> RpcTimeout, NodeDown ->
NodeDown, Adapter -> Adapter, DriverGone -> DriverGone, SpawnNotNegotiated
-> SpawnNotNegotiated).

Note: in the async tier, adapter send errors drain all pending wakers with
`Status::Unknown` before the driver exits, so transport-level errors surface
as `NodeDown` rather than `Adapter` (unlike the blocking sibling, which
surfaces them as `Adapter`). `DriverGone` fires when the async driver task
itself exits unexpectedly mid-call.

### Behavioural guarantees

1. **`sample` drives a complete start-sleep-analyse-stop sequence.**
   The remote BIF breakpoints are removed on every path where the async
   driver can still accept a cleanup request. `stop` is attempted after
   start failures where the request may have reached the remote:
   `RpcTimeout`, `NodeDown`, and malformed start replies. If the driver
   has already closed, the cleanup attempt may not cross the closed
   command channel.
   - *Start reply is a `{badrpc,_}` or non-integer shape:* `stop` is
     attempted before returning the decode error. Breakpoints may have
     been installed before the bad reply was sent.
   - *Start reply times out:* `stop` is attempted before returning
     `RpcTimeout`.
   - *Start observes `NodeDown`:* `stop` is attempted, but the closed
     driver can prevent a second wire send.
   - *Start returns `DriverGone` or `Adapter`:* no cleanup RPC can be
     issued through this handle; the original error is returned.
   - *Sleep step fails:* `stop` is always attempted after
     `sample_after_start` returns (error or ok), so breakpoints are
     removed even on sleep failure.
   - *Analyse fails:* `stop` is still attempted; the original error
     is returned.
   - *Analyse succeeds but `stop` fails:* the analyse result is
     returned; the `stop` error is silently discarded, leaving the
     caller aware that breakpoints may remain on the remote.
   - *Caller wants to detect `stop` failure:* use the fine-grained
     API (`start` / `analyse` / `stop` called separately) and inspect
     the `stop` result. The trade-off is documented in `docs/by-design.md`
     under "Why do `-live` `sample()` wrappers silently discard cleanup
     errors?".
2. **`start`/`pause`/`stop`/`restart` return counts, not unit.**
   The OTP BIFs return the number of matching instrumented
   functions as a non-negative integer. `pause` returns the same
   count `start` would for the same scope (cprof.erl `pause/3`:
   "the same as `start/*` with the same arguments would have
   returned"). This count is surfaced as `u64` so callers can
   confirm scope (e.g. `start(Module(m)) == 0` means `m` has no
   BEAM functions to instrument).
3. **`analyse/*` passes the reply verbatim to `erly_cprof::parse_term`.**
   No defensive coercion. `UnexpectedReply` fires for non-tuple shapes;
   `Decode` fires for tuple shapes that fail parse.
4. **Sleep timeout is window-aware.** The `timer:sleep/1` RPC deadline
   is `DEFAULT_RPC_TIMEOUT + duration` so a caller-supplied 30-second
   window does not trip the baseline 5-second timeout. This leg does
   not use the client value from `set_rpc_timeout`; that value covers
   fine-grained BIF methods and the start/analyse/stop legs of `sample`.
5. **`is_badrpc` is checked before any term-level match.** `extract_count`
   and `decode_analyse_reply` both call `is_badrpc(&reply)` before
   pattern-matching the success shape, per the live-node codec discipline
   (AGENTS.md pitfall).
6. **Decode errors do not invalidate the connection.** A `Decode` or
   `UnexpectedReply` error ends the call but leaves `CprofTokioClient`
   usable for subsequent calls. Errors at the dist layer (`Adapter`,
   `NodeDown`, `DriverGone`) invalidate the connection.
7. **No Drop cleanup RPC.** `cprof:stop/0` is only called explicitly
   (by the caller or by `sample`'s cleanup step). `close()` shuts down
   the async driver task cleanly. This matches the blocking sibling's
   pattern: lifecycle responsibility stays with the caller for the
   fine-grained API; `sample` handles its own teardown.

## Out of scope

### Out of domain

- **Node-bound construction.** Lives on `erly-node-tokio`
  (layer 7) per ADR 0025; the layer rule prevents
  `CprofTokioClient` (layer 5) from depending on it. The shipped
  entry point is `erly_node_tokio::Node::start_cprof_tokio`.
- **Differential oracle** -- not applicable; this is an adapter
  crate per ADR 0016. The wire-format oracle lives in `erly-cprof`
  and `erly-etf`.
- **Connection pooling** -- out of domain; compose with
  `erly-dist-pool-tokio`.
- **TLS transport** -- out of domain.
- **`to_file` / output formatting.** I/O and presentation; out-of-domain
  for a live RPC adapter.
- **Multi-node fan-out.** Composes `erly-cluster` for membership with one
  `CprofTokioClient` per node. This crate stays single-node.
- **Logging.** Foundation rule: return data, don't log.

### Deferred (with engineering reason)

- **Real-OTP integration tests for the async path.** The blocking
  sibling's `tests/realotp.rs` exercises the same OTP BIFs
  end-to-end; the async path exercises the same wire protocol
  via the shared `_internals`. *Engineering reason:* a parallel
  async integration test requires a tokio runtime around the
  same OTP test node fixture, which adds infra complexity for
  no new signal beyond what the blocking test already covers.
  The async drive loop itself is covered by the mock-async-
  adapter tests in `tests/reply_unwrapping.rs`.
- **Criterion benchmarks.** Per ADR 0015. Trigger: a caller
  with a sustained high-frequency profiling workload.

### Speculative ergonomics (ship when a caller anchors the shape)

- **`sample` with immediate analysis (no sleep).** A variant of
  `sample` that issues start, triggers a single RPC on the
  remote (e.g. a user-supplied function call), then analyses.
  Sugar over the existing fine-grained `start` / `analyse` /
  `stop` API; the shape of the "workload RPC" parameter is
  unanchored until a caller surfaces a concrete workload to
  drive between start and analyse.

## Definition of done for v0.1

- Re-exports: `DecodeError`, `Term` (from `erly-etf`);
  `SpawnNotNegotiated`, `ZeroCreation` (from `erly-rpc`); `Atom`, `Mfa`
  (from `erly-symbols`).
  `Rpc` (from `erly-rpc`); `NodeName` (from `erly-symbols`);
  `DistTokioError` (from `erly-erldist-tokio`, carried by `Connect`).
- `CprofTokioClient::connect`, `with_adapter`, `start`, `pause`,
  `analyse`, `analyse_limit`, `analyse_module`, `stop`, `stop_scoped`,
  `restart`, `restart_scoped`, `sample`, `rpc_timeout`,
  `set_rpc_timeout`, `peer`, `close` implemented and documented.
- `CprofTokioClientError` defined with all variants listed in this doc,
  including `WireEncode`, `ZeroCreation`, and `DriverGone`.
- `From<DriveError<E>>` implemented for `CprofTokioClientError`.
- `CprofScope` and `WireEncodeError` re-exported from `erly-cprof-blocking`.
- Analysis output types re-exported from `erly-cprof`.
- `DecodeError`, `Term`, `SpawnNotNegotiated`, `ZeroCreation`, `Atom`,
  and `Mfa` re-exported from their canonical crates.
- Layer 5 entry in `crates/xtask/src/main.rs::layer_map`.
- Workspace `Cargo.toml` member entry.
- Unit tests:
  - `src/error.rs` inline: per-variant display, `From<DriveError>`
    mappings for Timeout, NodeDown, Adapter, and DriverGone paths;
    Connect, InvalidWindow, RpcTimeout, NodeDown, spawn-negotiation,
    and wire-encode variant coverage.
  - `tests/reply_unwrapping.rs`: `start` SmallInteger / Integer /
    atom / tuple / badrpc paths; `pause` count / atom / scope-label
    (pause/0 vs pause/1) / badrpc / wire-target paths; `stop_scoped`
    and `restart_scoped` count / scope-label / badrpc / wire-target
    paths; `stop` and `restart` count paths;
    `stop` atom path; `analyse`, `analyse_limit`, and
    `analyse_module` happy, BadRpc, UnexpectedReply, and Decode paths;
    BigInt count paths; decode-error connection recovery; `sample`
    zero-duration, happy path, sleep-badrpc cleanup, start malformed
    reply cleanup, analyse failure cleanup, start-timeout cleanup, and
    start-NodeDown closed-driver behavior; failing-adapter NodeDown;
    peer() roundtrip.
- All five preflight gates green.
- Roadmap row added as `ready (v0.1)`.

## Performance budget

- Workload: one profiling pass per diagnostic run or test iteration.
  Not a high-frequency polling crate.
- Budget: per-call wrapper overhead under 100 microseconds at typical
  reply sizes (same bound as the blocking sibling; bottleneck is the
  network round trip plus window duration).
- Memory: O(reply size). The decoder allocates the full `CprofAnalysis`
  value; v0.1 does not stream.
- Benchmarks: deferred per ADR 0015. Trigger: a caller with a
  sustained high-frequency profiling workload.

## Test strategy

- **Unit tests** for per-error-variant display coverage and
  `From<DriveError<E>>` mapping in `src/error.rs`.
- **Mock-async-adapter tests** (`tests/reply_unwrapping.rs`):
  drive BIF methods through `MockAsyncAdapter`; exercise `BadRpc`,
  `UnexpectedReply`, `NodeDown`, `InvalidWindow`, and `sample` cleanup
  paths.
- **No oracle file.** Per ADR 0016 (adapter-crate carve-out):
  the wire-format oracle lives in `erly-cprof` and `erly-etf`.
- **No real-OTP integration test at v0.1** for the async path; the same
  wire protocol is covered end-to-end by the blocking sibling's
  `tests/realotp.rs`. Deferred; see Out of scope.

## Runtime stance

Async (tokio). Layer 5, same-layer edge to `erly-erldist-tokio` (also
layer 5) per ADR 0009. The drive loop uses `AsyncClient` from
`erly-rpc-tokio`; the adapter generic `A: AsyncAdapter + Send + 'static`
is required by `AsyncClient::spawn`. No salsa, no sync/blocking I/O in
the hot path.

## Open questions

1. **Should `sample` expose a configurable sleep timeout base?** v0.1
   uses `DEFAULT_RPC_TIMEOUT` (5s) plus `duration` for the sleep step.
   `set_rpc_timeout` tunes the fine-grained BIF methods and the
   start/analyse/stop legs of `sample`, but not the sleep leg's
   additional base budget. A caller with very large modules (slow
   `analyse`) or very tight latency budgets may want separate control
   over these values. Speculative ergonomics: no caller has hit the
   default yet. Same posture as the blocking sibling.

## Notes on design choices

- **`&self` on all BIF methods.** The async driver task owns the adapter.
  `CprofTokioClient` is a handle to a spawned task, not a state machine
  that needs exclusive access for each call. `&self` allows callers to
  issue overlapping calls if needed, though cprof semantics are
  inherently global on the remote node.
- **`sample(scope, duration)` calls `timer:sleep/1` remotely.** Unlike
  `msacc:start(Tmo)` which blocks on the BEAM side internally, cprof has
  no built-in windowed start. The cleanest way to hold the remote for a
  measurement window without requiring the caller to orchestrate a
  second connection or a process-based timer is a single `timer:sleep/1`
  RPC between start and analyse. The remote-sleep approach is standard
  practice in OTP profiling scripts.
- **`CprofScope` over raw arities.** Exposing `start/0,1,2,3` as
  separate methods would work, but a single `start(&scope)` entry point
  is cleaner for callers building configurable profiling harnesses.
- **`analyse`, `analyse_limit`, `analyse_module` as separate methods.**
  Three distinct signatures are cleaner than a single overloaded
  `analyse` that accepts optional parameters. The names directly mirror
  the OTP BIF arities.
- **`start` and `stop` return `u64` counts.** The raw OTP return value
  is the number of functions instrumented. Surfacing it lets callers
  detect scope misses. Discarding it would require a separate probe call.
- **No Drop cleanup RPC.** Fine-grained lifecycle is the caller's
  responsibility. `sample` handles its own stop cleanup. Mirrors the
  blocking sibling and avoids surprising network calls during drop.
- **`DriverGone` as a distinct error variant.** In the blocking tier,
  the driver runs on the caller's thread; task disappearance cannot
  happen. In the async tier, the spawned driver task can exit (panic,
  channel close under rare shutdown orderings) while a caller is
  suspended in `run_rpc`. `DriverGone` makes this class of failure
  diagnosable rather than manifesting as a hung future.

## Cross-references

Foundation primitives this live crate composes with:

- **Adapter trait.** Canonical at `erly-erldist` (sans-io tier, next to
  `DistMessage` / `DistEvent`); concrete impl in
  `erly-erldist-tokio::DistConnection` (plaintext). The `A: AsyncAdapter`
  generic on `CprofTokioClient` accepts any transport without code change
  at the call site.
- **Cleanup on disconnect (high relevance).** `cprof:start/*` installs
  call-count breakpoints on the remote node; if the caller hard-exits
  mid-window, those breakpoints persist until an operator runs
  `cprof:stop/0`. Pair the start with `erly-anchor` so a remote anchor
  process trapping EXIT runs `cprof:stop()` when the dist channel drops.
  `sample()` already wraps `stop` in its cleanup path for graceful exits;
  anchor closes the kill-9 gap.
- **Multi-peer.** Drive multiple `CprofTokioClient` instances from a
  `erly-dist-pool-tokio::Pool` for cluster-wide call-count profiling.
- **Discovery + fan-out.** `erly-cluster-strategy` for peer discovery;
  `erly-cluster-fanout` for "sample every cluster member's call counts
  during this window."
