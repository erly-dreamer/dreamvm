# erly-eprof-tokio

Status: ready
Release: v0.1
Layer: 5 (depends on `erly-symbols`, `erly-etf`,
`erly-eprof`, `erly-eprof-blocking`, `erly-file`,
`erly-rpc`, `erly-rpc-tokio`, `erly-erldist`,
`erly-erldist-tokio`)
Peer-OTP: R14B+ (same as `erly-eprof-blocking`; the eprof
gen_server redesign that stabilised the `start_profiling/1,2,3`
+ `stop_profiling/0` + `analyze/2` surface landed in R14B)

## What this crate is

The async tokio client for OTP's call-time profiling API. A tool
builder calls `EprofTokioClient::sample(scope, pattern, duration).await`
to run a controlled measurement window -- start the eprof gen_server,
log to a temp file, start_profiling, sleep remotely, stop_profiling,
analyze, retrieve the file, parse -- and get back an `EprofAnalysis`
value. Alternatively, the fine-grained controls (`start`, `log`,
`start_profiling`, `stop_profiling`, `analyze`, `analyze_procs`, `stop`)
are available for longer profiling passes.

The async counterpart of `erly-eprof-blocking`. Wire encoding is shared
via `erly-eprof-blocking::_internals`; only the drive loop differs
(`AsyncClient` from `erly-rpc-tokio` instead of `BlockingClient`).

This crate is the tokio client half of the `erly-eprof` capability
triplet (ADR 0029). The sans-io codec is `erly-eprof`; the blocking
sibling is `erly-eprof-blocking`. All three share the same wire shape
and method names.

## Gleader bootstrap

At connect time, `EprofTokioClient::connect` bootstraps the default
group leader via `erlang:whereis(user)`. This is mandatory: eprof's
gen_server inherits the rex worker's group leader, which defaults to the
synthesised `self_pid`. When `io:format/2` fires inside the gen_server
(notably `eprof.erl:791` during `print_bp_mfa`), it blocks forever
waiting for a reply from the dead synthesised pid. Setting the peer-side
`user` pid as the default group leader prevents that hang.

The bootstrap runs before `AsyncClient` is spawned: the raw adapter is
used directly (`bootstrap_gleader_on_rpc`) to issue one `erlang:whereis(user)`
RPC, install the returned pid on the `Rpc` state machine, then hand both
to `AsyncClient::spawn`. This is the same pattern as `erly-fprof-tokio`,
which faces the identical hang in fprof's profile/analyse GL capture.

Full mechanism notes live in `docs/upstream-footguns.md` under
"eprof:analyze/2 and fprof:profile/1 hang when the rpc:call Gleader slot
points at a dead process."

## In scope

### Crate-wide shape

```text
// Fixed timeout used by stop_profiling and analyze regardless of the
// per-client rpc_timeout setting. Re-exported at the crate root.
pub const ANALYZE_RPC_TIMEOUT: Duration; // = Duration::from_secs(30)

pub struct EprofTokioClient<A: AsyncAdapter + Send + 'static> { /* private */ }

impl EprofTokioClient<erly_erldist_tokio::DistConnection> {
    // Standalone constructor per ADR 0022 (fabricated self_pid).
    // Bootstraps the group leader before spawning the driver task.
    pub async fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, EprofTokioClientError>;
}

impl<A: AsyncAdapter + Send + 'static> EprofTokioClient<A> {
    // ADR-0024 constructor for sharing an existing adapter across
    // multiple BIF families or wiring a non-default transport (TLS,
    // bespoke). Bypasses connect when the caller already holds an
    // authenticated (adapter, rpc, peer_info) triple. Also the entry
    // point tests use to drive the lifecycle through a recording
    // MockAsyncAdapter. Gleader bootstrap intentionally skipped --
    // ADR-0024 callers handle bootstrap once at connect time.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self;

    // Per-client RPC timeout (default 5s). stop_profiling, analyze, and
    // analyze_procs always use ANALYZE_RPC_TIMEOUT (30s) regardless.
    // Use the _with_timeout variants below to control those calls
    // individually.
    pub fn rpc_timeout(&self) -> Duration;
    pub fn set_rpc_timeout(&mut self, timeout: Duration);

    pub fn peer(&self) -> &PeerInfo;
    pub async fn close(self) -> ShutdownResult;

    // Connectivity probe: sends erlang:node/0. Takes &self (not &mut self)
    // because the async driver task owns the adapter.
    pub async fn probe(&self) -> Result<Atom, EprofTokioClientError>;

    // Fine-grained controls. All take &self (not &mut self) per the
    // async pattern: the driver task owns the adapter.
    pub async fn start(&self) -> Result<(), EprofTokioClientError>;
    pub async fn log(&self) -> Result<(), EprofTokioClientError>;
    pub async fn start_profiling(
        &self,
        scope: &EprofScope,
        pattern: &EprofPattern,
    ) -> Result<(), EprofTokioClientError>;
    pub async fn stop_profiling(&self) -> Result<(), EprofTokioClientError>;
    pub async fn analyze(&self) -> Result<EprofAnalysis, EprofTokioClientError>;
    pub async fn analyze_procs(&self) -> Result<EprofAnalysis, EprofTokioClientError>;
    pub async fn stop(&self) -> Result<(), EprofTokioClientError>;

    // Per-call timeout overrides for the analyze-heavy methods.
    // Use these on nodes with thousands of loaded modules where the 30s
    // ANALYZE_RPC_TIMEOUT safe-default is insufficient.
    pub async fn stop_profiling_with_timeout(
        &self,
        timeout: Duration,
    ) -> Result<(), EprofTokioClientError>;
    pub async fn analyze_with_timeout(
        &self,
        timeout: Duration,
    ) -> Result<EprofAnalysis, EprofTokioClientError>;
    pub async fn analyze_procs_with_timeout(
        &self,
        timeout: Duration,
    ) -> Result<EprofAnalysis, EprofTokioClientError>;

    // Sugar: start gen_server, log, start_profiling, sleep,
    // stop_profiling, analyze, read_file, parse, stop gen_server.
    pub async fn sample(
        &self,
        scope: &EprofScope,
        pattern: &EprofPattern,
        duration: Duration,
    ) -> Result<EprofAnalysis, EprofTokioClientError>;
}
```

`EprofScope`, `EprofPattern`, `PatternPart`, and `PatternArity` are
re-exported from `erly-eprof-blocking`. `EprofAnalysis`, `EprofError`,
`EprofMode`, `EprofPid`, `EprofProcess`, `EprofRow`, and
`EprofTotalRow` are re-exported from `erly-eprof`. `DFlags`,
`HandshakeIdentity`, `HandshakeRole`, and `PeerInfo` are re-exported from
`erly-erldist`. `ConnectOptions` is re-exported from `erly-erldist-tokio`.
`ClosedReason` and `ShutdownResult` are re-exported from `erly-rpc-tokio`
so callers of `close()` and the `NodeDown { reason, .. }` variant can name
the types without a direct `erly-rpc-tokio` dependency.

Note: all BIF methods take `&self` (not `&mut self`) because the async
driver task owns the adapter. This differs from the blocking sibling
which takes `&mut self` (the BlockingClient is a stateful resource the
caller drives directly). For `EprofTokioClient`, the client is a handle
to a spawned task; `&self` allows callers to issue concurrent calls if
needed, though eprof semantics are inherently single-session on the
remote node.

### Error type

```text
#[derive(Debug, thiserror::Error)]
pub enum EprofTokioClientError {
    Connect(erly_erldist_tokio::DistTokioError),
    Adapter(Box<dyn StdError + Send + Sync>),
    BadRpc { call: &'static str, reason: Box<Term> },
    UnexpectedReply { call: &'static str, term: Box<Term> },
    Decode { call: &'static str, source: EprofError },
    FileRead(FileError),
    FileReadUtf8,
    NothingToAnalyze,
    AlreadyProfiling,
    SetProcessTraceFailed { failed_pid: Pid },
    InvalidWindow(&'static str),
    SpawnNotNegotiated(SpawnNotNegotiated),
    RpcTimeout { call: &'static str },
    NodeDown { call: &'static str, reason: ClosedReason },
    ZeroCreation(erly_rpc::ZeroCreation),
    DriverGone { call: &'static str },
}
```

`From<DriveError<E>>` implemented (maps Timeout -> RpcTimeout, NodeDown ->
NodeDown, Adapter -> Adapter, DriverGone -> DriverGone, SpawnNotNegotiated
-> SpawnNotNegotiated).

`From<SpawnNotNegotiated>`, `From<FileError>`, and `From<EprofError>`
implemented.

Note: in the async tier, adapter send errors drain all pending wakers with
`Status::Unknown` before the driver exits, so transport-level errors
surface as `NodeDown` rather than `Adapter` (unlike the blocking sibling).
`DriverGone` fires when the async driver task itself exits unexpectedly
mid-call.

### Temp file path

`/tmp/erly_eprof_tokio_<peer>.log` (note: `_tokio_` infix, not `_blocking_`
as in the blocking sibling). Two concurrent sessions on the same host
connected to the same peer node -- one blocking, one tokio -- use distinct
paths and do not race.

### Behavioural guarantees

The same guarantees as `erly-eprof-blocking` apply, with the following
async-specific notes:

1. **`sample` drives a complete lifecycle sequence.** Identical to the
   blocking sibling: `stop_profiling` is attempted if `start_profiling`
   succeeded; `eprof:stop/0` is always attempted after any post-step-1
   failure. The first failure is returned; cleanup errors are dropped.
2. **`start_profiling` is self-healing.** Calls `eprof:start/0` first
   (mirroring OTP's `start_internal()` in `eprof:start_profiling/3`);
   `already_started` is treated as success. Callers do not need a
   separate `start()` call.
3. **`stop_profiling` and `analyze`/`analyze_procs` use `ANALYZE_RPC_TIMEOUT`
   (30s) as a safe default.** Same reasoning as the blocking sibling:
   `stop_profiling` triggers `eprof`'s `collect_bpd` pass which calls
   `erlang:trace_info` per MFA across every module returned by
   `code:all_loaded()`. `analyze` walks the same table. Wall time scales
   with module count. `ANALYZE_RPC_TIMEOUT` (30s) is sized for small-to-
   medium nodes. For nodes with thousands of loaded modules use
   `stop_profiling_with_timeout`, `analyze_with_timeout`, or
   `analyze_procs_with_timeout` and set the deadline generously.
4. **No Drop cleanup RPC.** `eprof:stop/0` is only called explicitly.
   `close()` shuts down the async driver task. Drop also triggers a
   shutdown command, but does not issue any RPC.
5. **`stop_profiling`'s `profiling_already_stopped` is treated as
   success.** Same as the blocking sibling.
6. **`eprof:start/0` `already_started` is treated as success.** Same
   as the blocking sibling.
7. **`DriverGone` is a distinct error variant.** The async driver task
   can exit (panic, channel close) while a caller is suspended in
   `run_rpc`. `DriverGone` makes this diagnosable.

## Out of scope

### Out of domain

- **Node-bound construction.** The layer rule prevents
  `EprofTokioClient` (layer 5) from depending on `erly-node-tokio`
  (layer 7). Per ADR 0025, Node-bound construction lives as
  `Node::start_eprof_tokio` on `erly-node-tokio`.
- **Differential oracle** -- not applicable; this is an adapter
  crate per ADR 0016. The wire-format oracle lives in `erly-eprof`
  and `erly-etf`.
- **`eprof:profile/1..6`** -- out of domain; same as the blocking sibling.
- **`eprof:dump/0` / `eprof:dump_data/0`** -- out of domain.
- **File-based analysis with custom paths** -- out of domain for the
  single-session model.
- **Multi-node fan-out** -- out of domain; compose with
  `erly-dist-pool-tokio`.
- **TLS transport** -- out of domain.
- **Logging.** Foundation rule: return data, don't log.

### Deferred (with engineering reason)

- **Real-OTP integration tests for the async path.** The blocking
  sibling's `tests/realotp.rs` exercises the same OTP BIFs end-to-end;
  the async path exercises the same wire protocol via the shared
  `_internals`. *Engineering reason:* a parallel async integration test
  requires a tokio runtime around the same OTP test node fixture,
  which adds infra complexity. The blocking sibling's realotp tests
  already exercise the gleader bootstrap logic end-to-end (the
  fprof-tokio crate carries the same deferral).
- **Configurable temp file path** -- same deferral as the blocking sibling.
- **Criterion benchmarks.** Per ADR 0015. Trigger: a caller with a
  sustained high-frequency profiling workload.

## Definition of done for v0.1

- Re-exports: `Term` (from `erly-etf`); `SpawnNotNegotiated`,
  `ZeroCreation` (from `erly-rpc`); `Atom`, `Mfa`, `Pid` (from
  `erly-symbols`).
  `Rpc` (from `erly-rpc`); `NodeName` (from `erly-symbols`);
  `DistTokioError` (from `erly-erldist-tokio`, carried by `Connect`).
  `FileError` (from `erly-file`, carried by `FileRead`).
- `EprofTokioClient::connect`, `with_adapter`, `start`, `log`,
  `start_profiling`, `stop_profiling`, `analyze`, `analyze_procs`,
  `stop`, `sample`, `probe`, `rpc_timeout`, `set_rpc_timeout`, `peer`,
  `close` implemented and documented.
- `EprofTokioClientError` defined with all variants listed in this doc,
  including `FileRead`, `FileReadUtf8`, `NothingToAnalyze`,
  `AlreadyProfiling`, `SetProcessTraceFailed`, and `DriverGone`.
- `From<DriveError<E>>`, `From<SpawnNotNegotiated>`, `From<FileError>`,
  and `From<EprofError>` implemented.
- `EprofScope`, `EprofPattern`, `PatternPart`, `PatternArity`
  re-exported from `erly-eprof-blocking`.
- Analysis output types re-exported from `erly-eprof`.
- Layer 5 entry in `crates/xtask/src/main.rs::layer_map`.
- Workspace `Cargo.toml` member entry.
- Unit tests (21 in `src/`, 50 in `tests/reply_unwrapping.rs`):
  - `src/error.rs` inline (18): per-variant display, From impls,
    `From<DriveError>` for Timeout / NodeDown / Adapter / DriverGone;
    FileRead, FileReadUtf8, NothingToAnalyze, AlreadyProfiling,
    SetProcessTraceFailed variant coverage.
  - `src/client.rs` inline (3): log path per-peer uniqueness,
    sanitize_for_path character mapping, stable mock-peer path.
  - `tests/reply_unwrapping.rs` (50): start happy/already_started/badrpc/
    unexpected; stop happy/badrpc/unexpected; log ok/file-open-errors/badrpc;
    start_profiling happy/already_profiling/set_process_trace_failed/
    badrpc; start_profiling AllProcesses two-step expansion (pid-list
    reply then profiling_started reply); stop_profiling
    profiling_stopped/already_stopped/badrpc; analyze ok+file+parse
    (mode + totals)/nothing_to_analyze/badrpc/file-read-error/
    invalid-utf8/malformed-text; analyze_procs ok (mode + processes
    len)/nothing_to_analyze; probe happy/badrpc; sample zero-duration
    (InvalidWindow) / happy flow / sleep-badrpc cleanup; UnexpectedReply
    does not invalidate the connection; failing adapter surfaces as
    NodeDown; peer() roundtrip; `_with_timeout` variants (ok + short-
    deadline) for stop_profiling / analyze / analyze_procs.
- All five preflight gates green.
- Roadmap row added as `ready (v0.1)`.

## Performance budget

Same as `erly-eprof-blocking` (one profiling pass per diagnostic run).
Per-call wrapper overhead under 200 microseconds at typical reply sizes.
Benchmarks deferred per ADR 0015.

## Test strategy

- **Unit tests** for per-error-variant display coverage,
  `From<DriveError<E>>` mapping, and log-path helpers.
- **Mock-async-adapter tests** (`tests/reply_unwrapping.rs`): drive BIF
  methods through `MockAsyncAdapter`; exercise `BadRpc`, `UnexpectedReply`,
  `NodeDown`, `InvalidWindow`, `NothingToAnalyze`, `AlreadyProfiling`,
  `SetProcessTraceFailed`, `FileRead`, `sample` cleanup paths, and the
  `AllProcesses` two-step expansion (pid-list then profiling-started).
- **No oracle file.** Per ADR 0016 (adapter-crate oracle carve-out):
  wire-format oracle lives in `erly-eprof` and `erly-etf`.
- **No real-OTP integration test at v0.1** for the async path; deferred.
  See Out of scope.

## Runtime stance

Async (tokio). Layer 5, same-layer edge to `erly-erldist-tokio` (also
layer 5) per ADR 0009. The drive loop uses `AsyncClient` from
`erly-rpc-tokio`; the adapter generic `A: AsyncAdapter + Send + 'static`
is required by `AsyncClient::spawn`. No salsa, no sync/blocking I/O in
the hot path.

## Trust model

Same as `erly-eprof-blocking`. The remote node is authenticated via
cookie at the dist layer. `start_profiling` installs call-time trace
flags; `stop_profiling` removes them. The temp file at
`/tmp/erly_eprof_tokio_<peer>.log` is written and read on the remote
node; in single-tenant deployments this is acceptable.

## Open questions

1. ~~**Should `stop_profiling`/`analyze` expose a configurable per-call
   timeout?**~~ *Resolved.* `stop_profiling_with_timeout`,
   `analyze_with_timeout`, and `analyze_procs_with_timeout` are shipped.
   The non-suffixed methods retain `ANALYZE_RPC_TIMEOUT` (30s) as the
   safe default for small-to-medium nodes.
2. **Should `NothingToAnalyze` be `Ok(None)` instead of `Err`?** Same
   question as the blocking sibling; revisit if callers surface the
   distinction as actionable.

## Notes on design choices

- **`&self` on all BIF methods.** The async driver task owns the adapter.
  `EprofTokioClient` is a handle, not a state machine with mutable
  per-call state. `&self` allows callers to issue concurrent calls.
  Differs from the blocking sibling's `&mut self` (which drives the
  adapter directly on the caller's thread).
- **Gleader bootstrap before spawn.** `bootstrap_gleader_on_rpc` runs
  one raw RPC against the adapter before handing it to `AsyncClient`.
  This is the same pattern as `erly-fprof-tokio` and is necessary
  because the driver task's `Rpc` cannot be mutated after spawn
  (no `SetGleader` command on `DriverCmd`). The alternative (a
  `SetGleader` command) would complicate the driver protocol for a
  connect-once operation.
- **`_tokio_` infix in temp file path.** Avoids collision with the
  blocking sibling's `/tmp/erly_eprof_blocking_<peer>.log` when both
  clients connect to the same remote node from the same host.
- **Wire encoding shared via `_internals`.** All RPC envelope encoders
  live in `erly-eprof-blocking::_internals`. The tokio sibling re-uses
  them without duplication.

## Cross-references

Foundation primitives this live crate composes with:

- **Adapter trait.** Canonical at `erly-erldist`; concrete impl in
  `erly-erldist-tokio::DistConnection` (plaintext). The `A: AsyncAdapter`
  generic accepts any transport.
- **Cleanup on disconnect.** Same concern as the blocking sibling:
  `start_profiling` installs trace flags that persist until
  `stop_profiling`. Pair with `erly-anchor` for the kill-9 gap.
- **Multi-peer.** Drive multiple `EprofTokioClient` instances from
  `erly-dist-pool-tokio::Pool`.
- **Discovery + fan-out.** `erly-cluster-strategy` + `erly-cluster-fanout`.
