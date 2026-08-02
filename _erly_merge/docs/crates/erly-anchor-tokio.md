# erly-anchor-tokio

Status: ready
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

Node-bound construction lives on `erly-node-tokio` as
`Node::start_anchor_tokio`. It reuses an existing Node peer connection and
returns `(AsyncAnchorClient<NodeClientAdapter>, Pid, AsyncMailbox)` with a
real local process identity.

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
and `MIN_COMPANION_VERSION` are re-exported from `erly-anchor` so callers
need only one dep for the tokio client and its companion vocabulary.
`min_cleanup_timeout` is a codec function and is not forwarded: reaching
for it means taking the `erly-anchor` dependency deliberately.

`TermDescription` is the canonical type from `erly-etf`, re-exported
at the crate root through `erly-anchor` so callers can name public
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

The same surface cuts as the blocking sibling; reasoning stated
inline rather than inherited by reference.

- **Reconnection after disconnect.** The dist-pool crate's job. The
  anchor is moot once the channel is gone (peer-side cleanup has
  fired or is firing); re-establishing a connection is a different
  contract from cleanup-on-disconnect.
- **Peer discovery.** Cluster-strategy concern. The caller brings a
  `NodeName`; how they found the peer is out of scope.
- **System-level cleanup actions** (`code:purge/1`,
  `application:stop/1`, `init:stop/0`). Application-lifecycle
  operations, not caller-scoped cleanup. Callers who need them use
  `CleanupAction::Apply` with explicit intent.
- **Arbitrary code execution on the peer.** The `CleanupAction` enum
  is closed; `Apply` covers the long tail.
- **Salsa.** ADR 0003. Operational crate, not a query layer.
- **Logging.** Foundation rule. Errors are typed values surfaced
  through `AnchorTokioClientError`.
- **Backcompat before 1.0.** ADR 0007.
- **Integration into sibling crates** (`erly-cover-tokio`'s form-patch
  path, `ClusterCoverSession` fan-out). This crate ships the
  `AsyncAnchorClient` surface; wiring it into a downstream session is
  the caller crate's scope. `erly-cover-tokio` already tracks the
  form-patch deferral in its own scope doc.

### Deferred (with engineering reason)

- **Discover-and-adopt for orphan anchors.** A future
  `AsyncAnchorClient::list_existing` would query the companion for
  anchors already registered against the caller's `local_node` and
  return reattached handles. *Engineering reason:* the discovery path
  needs a new companion-side export (`erly_companion:list_anchors/1`)
  that does not exist in the bundled `.beam` matrix; adding it is a
  companion-version bump plus a per-OTP-major `.beam` rebuild. The
  tokio client owns its adapter (no borrows to re-acquire, unlike the
  blocking sibling), so the Rust-side reattachment surface is
  straightforward once the companion side exists. The orphan-as-
  safety-net posture already covers the cleanup contract without
  interactive access to the orphan.
- **Batched install / update.** Installing N anchors on the same peer
  costs N round-trips today; a batched shape would amortise.
  *Engineering reason:* the batched path needs a partial-success
  protocol on the companion side (what happens when anchor 3 of 5
  fails to spawn?) and a matching error-collation surface in Rust;
  neither exists. The per-anchor `install` stays the canonical path;
  the batch would be additive.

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
  OTP-release decoding delegates to `erly-anchor`'s direct decimal
  charlist accumulator and does not allocate a temporary string.
- **Benchmarks.** Deferred-with-trigger per ADR 0015. Trigger: first
  caller reports unacceptable install/update latency, OR another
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

- Re-exports: `Atom`, `NodeName`, `Pid` (from `erly-symbols`); `Rpc`
  (from `erly-rpc`); `DistTokioError` (from `erly-erldist-tokio`).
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
