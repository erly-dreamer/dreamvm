# erly-anchor-tokio

Status: ready (v0.1)
Release: v0.1
Layer: 7 (depends on `erly-anchor` (6), `erly-rpc-tokio` (5),
`erly-erldist-tokio` (5), `erly-rpc` (4), `erly-erldist` (4),
`erly-symbols` (1), `erly-etf` (2), `erly-companion-beams`)
Peer-OTP: 26.0+ (default range per
`docs/stewardship/peer-otp-range.md`)

## What this crate is

The tokio async sibling of `erly-anchor`. Exposes
`AsyncAnchorClient<A>` -- an owned async client that mirrors the
blocking `Anchor<'a, A>` surface using `erly-rpc-tokio::AsyncClient`
for the drive loop.

A tool builder calls `AsyncAnchorClient::connect` to establish a dist
channel, then `install` to load the `erly_companion` library onto the
peer and spawn the peer-side cleanup-on-disconnect process. When the
dist channel drops for any reason, the companion-side process detects
the loss via `erlang:monitor_node/2` and runs the registered actions.
Full lifecycle: `install`, `ping`, `update`, `cleanup_now`, `dismiss`,
`close`.

All companion protocol semantics (wire shapes, companion loading,
version probing, orphan semantics, action encoding) are identical to
the blocking sibling. This crate adds only the `AsyncClient` wiring
and the tokio-specific error variants. The decode logic is shared via
`erly_anchor::_decoding`.

Lifecycle-oriented single crate -- ADR 0017 sans-io / -live split does
not apply; the value-add is the lifecycle contract, not BIF wrapping.
ADR 0029 capability triplet applies: the sans-io codec lives in
`erly-anchor`; this crate is the tokio half.

## Scope

### Public surface

```text
pub struct AsyncAnchorClient<A: AsyncAdapter + Send + 'static> { ... }

impl AsyncAnchorClient<erly_erldist_tokio::DistConnection> {
    pub async fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, AnchorTokioClientError>;
}

impl<A: AsyncAdapter + Send + 'static> AsyncAnchorClient<A> {
    // ADR-0024 constructor: adapter sharing / non-default transport;
    // skips gleader bootstrap; also backs MockAsyncAdapter tests.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self;

    pub fn rpc_timeout(&self) -> Duration;
    pub fn set_rpc_timeout(&mut self, timeout: Duration);
    pub fn peer(&self) -> &PeerInfo;

    /// Peer-side anchor pid. `None` before `install`; `Some` after.
    pub fn anchor_pid(&self) -> Option<&Pid>;

    pub async fn close(self) -> ShutdownResult;

    /// Install companion + spawn peer-side anchor process.
    pub async fn install(
        &mut self,
        local_node: NodeName,
        actions: Vec<CleanupAction>,
        timeout: Duration,
    ) -> Result<(), AnchorTokioClientError>;

    pub async fn update(
        &mut self,
        actions: Vec<CleanupAction>,
        timeout: Duration,
    ) -> Result<(), AnchorTokioClientError>;

    pub async fn ping(
        &mut self,
        timeout: Duration,
    ) -> Result<(), AnchorTokioClientError>;

    /// Consumes self.
    pub async fn cleanup_now(
        self,
        timeout: Duration,
    ) -> Result<(), AnchorTokioClientError>;

    /// Consumes self. Exits anchor WITHOUT running actions.
    pub async fn dismiss(
        self,
        timeout: Duration,
    ) -> Result<(), AnchorTokioClientError>;
}
```

### Error type

```text
pub enum AnchorTokioClientError {
    Connect(erly_erldist_tokio::DistTokioError),
    Adapter(Box<dyn Error + Send + Sync>),
    Companion(CompanionError),
    BadRpc { call: &'static str, reason: Box<Term> },
    UnexpectedReply { context: &'static str, term: TermDescription },
    OrphanedInstall { last_known_state: OrphanState },
    ActionCountOverflow(ActionCountOverflow),
    CleanupTimeoutTooShort { action_count, provided, minimum },
    SpawnNotNegotiated(SpawnNotNegotiated),
    // Tokio-specific additions:
    RpcTimeout { call: &'static str },
    NodeDown { call: &'static str, status: Box<erly_rpc::Status>, reason: ClosedReason },
    ZeroCreation(erly_rpc::ZeroCreation),
    DriverGone { call: &'static str },
}
```

`CompanionError`, `OrphanState`, `ActionCountOverflow`, `CleanupAction`,
`MIN_COMPANION_VERSION`, and `min_cleanup_timeout` are re-exported from
`erly-anchor` so consumers need only one dep for the tokio client and
its companion vocabulary.

`TermDescription` is the canonical type from `erly-etf`, re-exported
at the crate root through `erly-anchor` so consumers can name public
error fields without adding `erly-etf` directly.

## Oracle carve-out

Per ADR 0016 (adapter-crate oracle carve-out extended by ADR 0036 to
host crates), this crate does not maintain its own differential oracle.
The companion protocol wire shapes are defined and tested by
`erly-anchor`'s `tests/realotp.rs`; the shared decode logic lives in
`erly_anchor::_decoding`. This crate exercises the decode path via
mock-adapter tests that feed the same reply shapes; correctness of the
shapes against OTP is guaranteed by `erly-anchor`'s oracle. ADR 0016
carve-out applies honestly: this crate threads codec bytes through the
`AsyncClient` adapter without interpreting OTP reply terms itself
(interpretation is in `erly_anchor::_decoding`).

## Out of scope

### Out of domain

- Same as `erly-anchor`: reconnection after disconnect, peer discovery,
  system-level cleanup actions, arbitrary code execution on the peer,
  salsa, logging, backcompat before 1.0.

### Deferred

- **Form-patch path consumer in cover-tokio.** The `AsyncAnchorClient`
  unblocks `erly-cover-tokio`'s form-patch and `ClusterCoverSession`
  deferrals; consuming it is cover-tokio's buildout chunk, not this
  crate's. The unblock-trigger is met by this crate reaching
  `Status: ready`.
- **Discover-and-adopt for orphan anchors.** Same engineering reason
  as `erly-anchor`; deferred until a consumer profile surfaces.
- **Batched install / update.** Same as `erly-anchor`.

## Performance budget

- **Cold path.** `install` is one round-trip for `system_info(otp_release)`,
  one round-trip for the version probe, and one round-trip for
  `install_anchor`. Each awaits a `run_rpc_with_timeout` on the
  `AsyncClient` drive loop; latency is dominated by the dist round-trip
  (sub-millisecond on loopback, tens of milliseconds on a typical LAN).
  Crate-local work -- encode + decode + future setup -- is microseconds.
- **Warm path.** `update`, `ping`, `cleanup_now`, `dismiss` are each
  one `run_rpc_with_timeout` await. Per-call crate-local overhead is
  microseconds. No steady-state polling; the drive loop idles between calls.
- **"Don't be embarrassing".** The crate adds no work beyond what the
  underlying `AsyncClient` and RPC encoding demand. p99 install
  round-trip should be under 100ms on loopback with a healthy peer;
  any crate-local overhead above that is a regression.
- **Benchmarks.** Deferred-with-trigger per ADR 0015. Trigger: first
  consumer reports unacceptable install/update latency, OR another
  `-tokio` capability crate gains a real bench harness we can mirror
  (e.g. `erly-rpc-tokio`). The async drive-loop adds scheduling
  overhead absent in the blocking sibling; a benchmark is the right
  tool to quantify it once a realistic workload exists.

## Test strategy

- **Lifecycle tests** (`tests/lifecycle.rs`, 17 tests):
  drive-loop sequential calls, drop-no-envelope, error-variant paths,
  orphan semantics, via `MockAsyncAdapter`.
- **Reply-unwrapping tests** (`tests/reply_unwrapping.rs`, 14
  `#[tokio::test]`): per-BIF happy paths via `MockAsyncAdapter`.
- **Real-OTP integration tests** (`tests/realotp.rs`, 3
  `#[tokio::test(flavor = "multi_thread")]`): disconnect fires cleanup,
  explicit cleanup_now, dismiss keeps state. Self-skipping via
  `OtpFixture::start` returning `None`.
- **Inline error tests** (`src/error.rs`, 13 `#[test]`): per-variant
  `Display` and `From` impl coverage for `AnchorTokioClientError`.

## Definition of done for v0.1

- `AsyncAnchorClient` + six async methods (`install`, `ping`, `update`,
  `cleanup_now`, `dismiss`, `close`) + `connect` + `with_adapter`
  implemented as documented.
- `AnchorTokioClientError` covers all blocking variants + four
  tokio-specific additions (`RpcTimeout`, `NodeDown`, `ZeroCreation`,
  `DriverGone`).
- Mid-install orphan semantics: `NodeDown` -> `DisconnectFired`;
  `RpcTimeout` -> `Unknown`; `Adapter` -> `DisconnectFired`. Tested
  by mock-adapter scripts.
- Mock-adapter unit / lifecycle tests (`tests/lifecycle.rs`,
  `tests/reply_unwrapping.rs`) via
  `erly_otp_harness::mock_async::MockAsyncAdapter`: one test per
  error variant, install/update/ping/cleanup_now/dismiss envelope
  assertions.
- Real-OTP integration test (`tests/realotp.rs`) via
  `erly_otp_harness::OtpFixture`: same three scenarios as
  `erly-anchor/tests/realotp.rs` (disconnect fires cleanup,
  explicit cleanup_now, dismiss keeps state).
- Layer 7 entry in `crates/xtask/src/main.rs::layer_map`.
- Workspace member in root `Cargo.toml`.
- All five gates green: `cargo build --workspace`, `cargo clippy
  --workspace --all-targets -- -D warnings`, `cargo test --workspace`,
  `cargo fmt --check --all`, `cargo xtask check-layers`.
- Scope-doc Status set to `ready (v0.1)`.
- `docs/design/02-roadmap.md` row updated.
- `docs/crates/erly-cover-tokio.md` Deferred section updated.
