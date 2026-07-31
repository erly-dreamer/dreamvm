# erly-cover-tokio

Status: ready
Release: v0.1
Layer: 7 (application-tier; depends on `erly-symbols`, `erly-etf`,
`erly-erldist`, `erly-erldist-tokio`, `erly-rpc`, `erly-rpc-tokio`,
`erly-cover-blocking`)
Peer-OTP: 27.0+ required for the native path on
`Function`/`FunctionCounters`/`Line`/`LineCounters` modes. `Auto`
resolves as follows: `Branch` -> `FormPatch` (deferred in v0.1);
`Function`/`FunctionCounters` with `coverage_support = true` ->
`Native`; `Line`/`LineCounters` with `coverage_support = true` ->
`Native`; `Line`/`LineCounters` with `coverage_support = false` ->
`FormPatch` (deferred); `Function`/`FunctionCounters` with
`coverage_support = false` -> `CoverModeUnsupported`.

## What this crate is

The async tokio control plane for BEAM native-path code coverage. A tool
builder points it at a connected peer and asks "what code is executing right
now?"; the crate handles the rest: probing capability, setting the
coverage mode, per-module counter survey, lifecycle.

This is the async (tokio) half of the `erly-cover` capability triplet
(ADR 0029). The sans-io codec is `erly-cover`; the blocking sibling is
`erly-cover-blocking`. All three share the same wire shape and BIF names.

**v0.1 scope:** the native path only (OTP 27+ JIT-level instrumentation
via `code:set_coverage_mode/1`, `code:get_coverage/2`,
`code:reset_coverage/1`, `code:coverage_support/0`). The form-patch path
and `ClusterCoverSession` multi-peer fan-out are deferred; see
*Out of scope -> Deferred*.

The crate is **single-crate lifecycle-oriented** per AGENTS.md guidance.
ADR 0017's sans-io / `-live` split does not apply; the codec lives in
`erly-cover` (sans-io); the value-add here is async composition + lifecycle
(capability probe / mode install / counter survey), not BIF wrapping. Same
shape as `erly-eprof-tokio`, `erly-fprof-tokio`.

Tool builders reach for this crate when they need:

- An async native coverage session on OTP 27+ peers.
- A dead-code survey driven over a live tokio-based dist connection.
- A canary-promote gate that asks "did the new code path actually execute?"
  with non-blocking I/O.
- Function-level or line-level coverage over tokio, with the same
  `CoverageSnapshot` type as the blocking sibling.

References:

- `~/github/erlang/otp/lib/kernel/src/code.erl`:
  `coverage_support/0` (line 2358-2359),
  `set_coverage_mode/1` (line 2318-2322),
  `get_coverage/2` (line 2220-2232),
  `reset_coverage/1` (line 2347-2350).
- `~/github/erlang/otp/erts/emulator/beam/erl_bif_coverage.c`:
  `code_coverage_support_0` (line 40), `code_set_coverage_mode_1` (line 50).

See `docs/crates/erly-cover-blocking.md` for the full OTP semantics,
behavioural guarantees, and path selection logic. This crate mirrors
the native-path subset of the blocking sibling.

## Scope

A `CoverTokioClient<A: AsyncAdapter>` for single-peer async native-path
sessions. `CoverConfig`, `CoverPath`, `CoverageMode`, `ModuleFilter`,
`AnchorPolicy`, and the snapshot types are re-exported via
`erly-cover-blocking` (which re-exports them from `erly-cover-types`);
no duplication.

### Public surface

```text
pub struct CoverTokioClient<A: AsyncAdapter + Send + 'static> {
    // Owns: AsyncClient (driver task + cmd channel), PeerInfo,
    // resolved CoverPath + CoverageMode, instrumented-module list.
    // No lifetime parameters; safe to move across await points.
    // No tokio::sync::Mutex; state split between handle and driver task.
}

impl CoverTokioClient<erly_erldist_tokio::DistConnection> {
    pub async fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &erly_erldist_tokio::ConnectOptions,
    ) -> Result<Self, CoverTokioClientError>;
}

impl<A: AsyncAdapter + Send + 'static> CoverTokioClient<A> {
    // ADR-0024 constructor for sharing an existing adapter across
    // multiple BIF families or wiring a non-default transport (TLS,
    // bespoke). Bypasses connect; also backs MockAsyncAdapter tests.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self;

    // Session lifecycle

    /// Probe, resolve path, set_coverage_mode, record module set.
    pub async fn begin(
        &mut self,
        config: CoverConfig,
    ) -> Result<(), CoverTokioClientError>;

    /// Snapshot current counters (no reset).
    pub async fn snapshot(&self) -> Result<CoverageSnapshot, CoverTokioClientError>;

    /// Zero the counters in place.
    pub async fn reset(&self) -> Result<(), CoverTokioClientError>;

    /// Snapshot + reset with bounded per-phase pipelining; not atomic.
    pub async fn snapshot_and_reset(
        &self,
    ) -> Result<CoverageSnapshot, CoverTokioClientError>;

    /// Final snapshot + cleanup. Client can call begin() again after.
    pub async fn end(&mut self) -> Result<CoverageSnapshot, CoverTokioClientError>;

    // Standalone BIF

    /// Probe code:coverage_support/0 directly.
    pub async fn coverage_support(&self) -> Result<bool, CoverTokioClientError>;

    // Recipe

    /// begin -> run closure -> end. Returns (R, CoverageSnapshot).
    pub async fn between<F, Fut, R>(
        &mut self,
        config: CoverConfig,
        f: F,
    ) -> Result<(R, CoverageSnapshot), CoverTokioClientError>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = R>;

    // Accessors

    pub fn rpc_timeout(&self) -> Duration;
    pub fn set_rpc_timeout(&mut self, timeout: Duration);
    pub fn peer(&self) -> &PeerInfo;
    /// Resolved path (Native/FormPatch); CoverPath::Auto if session not begun.
    pub fn path(&self) -> CoverPath;

    // Shutdown

    pub async fn close(self);
}

// Re-exported shared types (no duplication):
// CoverConfig, CoverPath, CoverageMode, AnchorPolicy, ModuleFilter,
// CoverageSnapshot, ModuleCoverage, FunctionCoverage, ClauseCoverage,
// LineCoverage, BranchCoverage, BranchKind, BranchLabel, TermDescription.
```

Node-bound construction lives on `erly-node-tokio` as
`Node::start_cover_tokio`. It reuses an existing Node peer connection and
returns `(CoverTokioClient<NodeClientAdapter>, Pid, AsyncMailbox)` with a
real local process identity.

`TermDescription` is the canonical type from `erly-etf`
(`pub use erly_etf::TermDescription;` in this crate's `error.rs`).

### Error type

```text
pub enum CoverTokioClientError {
    Connect(erly_erldist_tokio::DistTokioError),
    Adapter(Box<dyn Error + Send + Sync>),
    CoverNotAvailable { reason: String },
    CoverModeUnsupported { mode: CoverageMode, path: CoverPath },
    FormPatchDeferred { reason: &'static str },
    SpawnNotNegotiated(SpawnNotNegotiated),
    BadRpc { call: &'static str, reason: Box<Term> },
    UnexpectedReply { context: &'static str, term: TermDescription },
    NotCovered { module: Atom },
    SessionNotBegun { call: &'static str },
    CoverageSupportUndef,
    Backend { source: Box<dyn Error + Send + Sync + 'static> },
    RpcTimeout { call: &'static str },
    NodeDown { call: &'static str, reason: ClosedReason },
    DriverGone { call: &'static str },
    ZeroCreation(ZeroCreation),
}
```

`From<DriveError<E>> for CoverTokioClientError` satisfies the
`AsyncClient<A, E>` bound.

### Path selection

`begin` follows the same resolution logic as the blocking sibling
(`erly-cover-blocking::path::resolve_path`):

1. Explicit `FormPatch` -> `FormPatchDeferred` immediately (deferred in v0.1).
2. Otherwise probe `code:coverage_support()`.
3. Pass `(requested, coverage_support, mode)` to `resolve_path`.
4. If the resolved path is `FormPatch` (e.g. `Auto + Branch`, or
   `Auto + Line/LineCounters + no coverage_support`) ->
   `FormPatchDeferred`.
5. If `resolve_path` returns `CoverModeUnsupported` (e.g.
   `Auto + Function/FunctionCounters + no coverage_support`) ->
   surfaced as `CoverModeUnsupported`.
6. Otherwise `Native` proceeds to `set_coverage_mode`.

The path resolution re-uses the blocking sibling's `_internals::path`
module (no duplication).

### Anchor note

`CoverConfig::anchor_policy` is accepted for API parity with the blocking
sibling but has no effect at v0.1. Anchor integration is deferred along
with the form-patch path (the anchor is primarily needed for cleanup
of instrumented modules; native-path cleanup is stateless. Stopping
coverage mode on the peer is sufficient).

## Out of scope

### Out of domain

- **Coverage data persistence and reporting.** Presentation is downstream.
- **Code execution / test running.** Caller's job.
- **Logging.** Foundation rule. Errors are typed values.
- **Salsa.** ADR 0003.
- **Blocking runtime.** Handled by `erly-cover-blocking`.

### Deferred (with engineering reason)

- **Form-patch path.** Rewriter + recompile + hot-load; requires
  `erly_companion` helpers and `erly-anchor-tokio` integration for
  cleanup. *Engineering reason:* `erly-anchor-tokio` now ships (v0.1,
  ready); the remaining work is wiring the form-patch rewriter, the
  hot-load sequence, and `AsyncAnchorClient` through the tokio session.
  The native path covers the common cases (`Function` /
  `FunctionCounters` / `Line` / `LineCounters` on OTP 27+); callers
  needing branch coverage, Elixir line coverage, or OTP < 27 today use
  `erly-cover-blocking`, which ships the full form-patch surface.

- **`ClusterCoverSession` (multi-peer fan-out).** Fleet-wide async surveys
  via `erly-cluster-fanout`. *Engineering reason:* `erly-anchor-tokio`
  now ships (v0.1, ready), unblocking this work. Remaining: wiring
  `AsyncAnchorClient` into the per-peer cleanup protocol and integrating
  with `erly-cluster-fanout`'s async fleet session. The blocking sibling
  covers cluster-wide surveys today; the async path mirrors the same
  fan-out semantics when it lands.

- **Anchor integration on native path.** `AnchorPolicy::RequireAnchor`
  accepted but does not install an anchor. *Engineering reason:* native
  path cleanup is stateless (stopping coverage mode on the peer suffices;
  there are no counter arrays to purge). The blocking sibling uses anchors
  primarily for form-patch cleanup. Anchor integration for the tokio
  native path would only matter for disconnect-safe coverage-mode teardown
  on peer crash; today the peer's own restart is the recovery path, and
  the form-patch path (which does need anchors) carries the integration
  when it lands.

- **Real-OTP integration tests.** Live dist, OTP 27+.
  *Engineering reason:* the mock-based reply-unwrapping suite
  (`tests/reply_unwrapping.rs`) covers the full encode/decode path for
  every native-path BIF and error variant. The live differential (real
  OTP peer driving `set_coverage_mode` / `get_coverage` end-to-end) is
  not yet authored for the tokio path; the blocking sibling ships it
  via `OtpFixture` self-skip (`tests/realotp.rs`), and the tokio sibling
  follows the same pattern when the test is written. The gap is test
  authoring, not infrastructure: the `OtpFixture` harness and self-skip
  convention are available from the blocking sibling.

- **Criterion benchmarks.** Deferred-with-trigger per ADR 0015.
  *Engineering reason:* latency overhead is the driver task + oneshot
  channel (microseconds per call). A crate-local measured budget is
  speculative ergonomics until a caller reports a latency regression
  pointing at the async overhead rather than the RPC round trip.

## Definition of done for v0.1

- Re-exports: `Term` (from `erly-etf`); `SpawnNotNegotiated`,
  `ZeroCreation`, `Rpc` (from `erly-rpc`); `Atom`, `NodeName` (from
  `erly-symbols`); `AsyncAdapter` (from `erly-erldist`, the bound on
  `CoverTokioClient<A>`); `DistTokioError` (from `erly-erldist-tokio`,
  carried by `CoverTokioClientError::Connect`).
- `CoverTokioClient<A>` with the full native-path session surface
  (`begin`, `snapshot`, `reset`, `snapshot_and_reset`, `end`, `between`,
  `coverage_support`, `rpc_timeout`/`set_rpc_timeout`, `peer`, `close`).
  No `unsafe`, no `panic!` on user input, no `unwrap` outside tests.
- `CoverTokioClientError` with all native-path variants; `From<DriveError<E>>`
  impl; `From<SpawnNotNegotiated>` impl.
- Shared types re-exported via `erly-cover-blocking` without duplication.
  `pub use erly_etf::TermDescription;` in `error.rs`; no local
  redefinition.
- Parse helpers reused from `erly-cover-blocking::_internals`; no copy.
- `tests/reply_unwrapping.rs` with `MockAsyncAdapter`: coverage_support
  paths (true/false/undef-badrpc/unexpected), begin paths (FormPatch
  deferred/Branch deferred/no-support/happy), snapshot/reset/end lifecycle,
  not-covered skip, line mode, NodeDown, peer(), timeout.
- Unit tests in `src/error.rs` covering each variant's display and the
  `From<DriveError>` mapping.
- Layer-7 entry in `crates/xtask/src/main.rs::layer_map`. All five
  workspace gates green.
- Scope-doc Status set to `ready (v0.1)` and per-crate row added to
  `docs/design/02-roadmap.md`.

## Test strategy

- **Unit tests** (`src/error.rs`): one test per error variant display + From
  impls for `DriveError` mapping.
- **Reply-unwrapping tests** (`tests/reply_unwrapping.rs`): `MockAsyncAdapter`
  scripted replies for each native BIF; one test per error-variant arm (for
  the native-path arms); lifecycle envelope assertions.
- **Real-OTP integration tests:** deferred (see above).
- **No oracle file.** Per ADR 0016 (adapter-crate oracle carve-out), the
  wire shapes are owned by `erly-rpc`, `erly-cover-blocking`, and the OTP
  BIFs. The real-OTP integration test is the live differential surface.

## Trust model

Same as `erly-cover-blocking`: peer is cookie-authenticated at the dist
layer. Native-path coverage is tier-2 (mutate-with-risk: changes peer
counter state but does not load arbitrary code). Caller accepts that
risk by calling `begin`. Same-access caveat applies.

## Performance budget

- **Native path.** Per-counter read is a `persistent_term` lookup plus an
  atomic load. Driver task overhead is one oneshot channel + tokio waker
  per RPC call (microseconds). Snapshot and reset keep at most 64 module RPCs
  in flight, matching the async RPC driver's command-channel bound. OTP's
  `code:get_coverage/2` and `code:reset_coverage/1` operate independently per
  module, so the client preserves result order without serializing network
  round trips. "Don't be embarrassing" for v0.1.
- **Benchmarks.** Deferred-with-trigger per ADR 0015. Trigger: a workload
  where async survey latency dominates a measurable caller outcome.

## Runtime stance

Tokio async throughout. `CoverTokioClient: Send` (no lifetime parameters,
no `Rc`/`RefCell`). Uses `AsyncClient` from `erly-rpc-tokio` which spawns
a driver task; the handle communicates via mpsc + oneshot channels. No
`tokio::sync::Mutex` in the client handle (state is split between the
handle and the driver task; the borrow-checker hazard from the blocking
sibling does not arise here). No logging.
