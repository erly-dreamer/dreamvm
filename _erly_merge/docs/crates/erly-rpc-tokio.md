# erly-rpc-tokio

Status: ready
Release: v0.2
Layer: 5
Peer-OTP: not directly applicable (driver tier)

## What this crate is

Async RPC driver tier. Provides the per-peer driver
primitives consumed by `erly-dist-pool-tokio`,
`erly-node-tokio`, and the `erly-X-tokio` capability
clients. Wraps the sans-io `erly-rpc::Rpc` state machine
in an async-shaped driver that interleaves adapter polling,
event processing, outbound sending, and per-pending reply
correlation.

Sibling of `erly-rpc-blocking`. The `Rpc` state machine
itself stays sans-io in `erly-rpc`; this crate adds the
async driver and a thin `AsyncClient<A, E>` standalone
wrapper.

## Scope

### Public surface

```rust
pub use erly_rpc::{Rpc, PendingId, Status, RpcEnvelope};
pub use erly_erldist::AsyncAdapter;

pub struct AsyncRpcDriver<A: AsyncAdapter> { /* opaque */ }

impl<A: AsyncAdapter> AsyncRpcDriver<A> {
    /// Construct a driver from an adapter and an Rpc state
    /// machine using the default [`DriverConfig`].
    pub fn new(adapter: A, rpc: Rpc) -> Self;

    /// Construct a driver with explicit configuration.
    pub fn with_config(adapter: A, rpc: Rpc, config: DriverConfig) -> Self;

    /// Run one inbound-event cycle plus bounded outbound
    /// sends, then yield. The host (pool / node task) calls
    /// this in a loop interleaved with command intake via
    /// tokio::select!.
    pub async fn step(&mut self) -> StepResult;

    /// Issue an `rpc:call`: allocate a PendingId from the Rpc,
    /// register the waker, and put the request on the wire via
    /// the adapter BEFORE returning. The PendingId is always
    /// returned (for later cancellation); the `Result` is the
    /// send outcome. Sending here -- rather than enqueuing for
    /// the next `step()` -- keeps a caller's per-call timeout
    /// honest: it starts only after the request is on the wire
    /// (OTP `gen:call` starts its deadline only after sending).
    pub async fn issue_call(
        &mut self,
        module: Atom,
        function: Atom,
        args: erly_etf::Term,
        reply_tx: tokio::sync::oneshot::Sender<CallOutcome>,
    ) -> (PendingId, Result<(), A::Error>);

    /// Cancel a pending call: drop the waker and call
    /// Rpc::cancel(id). Idempotent.
    pub fn cancel(&mut self, pending_id: PendingId);

    /// Shutdown: drain pending wakers (each receives a Closed
    /// signal) and return. The adapter is dropped; no send is
    /// attempted on the way out.
    pub async fn shutdown(self);
}

pub enum StepResult {
    Continue,
    Closed { reason: ClosedReason },
    AdapterError(Box<dyn std::error::Error + Send + Sync>),
}

pub enum ClosedReason {
    Graceful,
    NetTickTimeout,
    ConnectionClosed,
    SendNetTickFailed,
}

/// What a registered waker receives. `Status` alone cannot
/// carry the close reason (it is the sans-io correlation
/// result), so the driver wraps it: a resolved reply (even one
/// that raced a close -- reply-wins) arrives as `Reply`, and a
/// close before the reply arrives as `Closed` carrying the
/// real OTP nodedown reason.
pub enum CallOutcome {
    Reply(Status),
    Closed(ClosedReason),
}

/// The shared driver-loop function. Both `AsyncClient` and
/// `erly-dist-pool-tokio`'s per-peer task call this; defining
/// it once here prevents two copies of the select! loop.
/// `events_tx` is optional: pass `None` when the host does not
/// need lifecycle events (a standalone `AsyncClient` that only
/// cares about per-call oneshot results).
pub async fn drive_loop<A: AsyncAdapter>(
    mut driver: AsyncRpcDriver<A>,
    mut cmd_rx: tokio::sync::mpsc::Receiver<DriverCmd>,
    events_tx: Option<tokio::sync::mpsc::Sender<DriverEvent>>,
);

pub enum DriverCmd {
    // The driver allocates the PendingId internally and returns
    // it on `id_tx` so the caller can issue a Cancel on timeout.
    IssueCall {
        module: Atom,
        function: Atom,
        args: erly_etf::Term,
        reply_tx: tokio::sync::oneshot::Sender<CallOutcome>,
        id_tx: tokio::sync::oneshot::Sender<PendingId>,
    },
    Cancel { pending_id: PendingId },
    Shutdown,
}

pub enum DriverEvent {
    Closed { reason: ClosedReason },
    /* internal events for the pool / node host */
}

/// Default per-call RPC round-trip deadline used by a freshly-built
/// `AsyncClient` until `set_rpc_timeout` overrides it. 5 seconds.
pub const DEFAULT_RPC_TIMEOUT: Duration;

/// Result of `AsyncClient::shutdown`.
pub struct ShutdownResult {
    /// `true` if the driver task exited cleanly; `false` if it panicked.
    pub clean: bool,
}

/// Standalone async client base. Spawns its own driver task
/// via `drive_loop`; callers who already have a pool / node
/// task should use `drive_loop` directly with their existing
/// task.
///
/// Generic over the caller's wrapping error type `E`. The
/// per-capability client crates (`erly-X-tokio`) define their
/// own concrete error enum and pass it as `E`. There is no
/// `BlockingError`-equivalent trait in `erly-rpc-tokio`; the bound on `E` is
/// `std::error::Error + Send + Sync + 'static` plus a `From`
/// impl from the relevant adapter / codec errors that the
/// client crate provides.
pub struct AsyncClient<A: AsyncAdapter, E>
where E: std::error::Error + Send + Sync + 'static
        + From<DriveError<A::Error>>
{
    /* opaque; holds the driver task JoinHandle + cmd channel */
}

impl<A: AsyncAdapter, E> AsyncClient<A, E>
where E: std::error::Error + Send + Sync + 'static
        + From<DriveError<A::Error>>
{
    /// Spawn a driver task and return a client handle. The
    /// caller's runtime owns the task; drop the client to
    /// cleanly shut down.
    pub fn spawn(adapter: A, rpc: Rpc) -> Self;

    /// The per-call RPC timeout. Defaults to `DEFAULT_RPC_TIMEOUT`.
    pub fn rpc_timeout(&self) -> Duration;

    /// Set the per-call RPC timeout.
    pub fn set_rpc_timeout(&mut self, timeout: Duration);

    /// Run one RPC round trip with the client's configured
    /// timeout. The driver allocates the PendingId internally
    /// (via DriverCmd::IssueCall), so the caller passes only the
    /// envelope. `run_rpc_with_timeout` overrides the deadline.
    pub async fn run_rpc(
        &self,
        envelope: RpcEnvelope,
    ) -> Result<erly_etf::Term, E>;

    pub async fn run_rpc_with_timeout(
        &self,
        envelope: RpcEnvelope,
        timeout: Duration,
    ) -> Result<erly_etf::Term, E>;

    /// Shut down the driver task cleanly.
    pub async fn shutdown(self) -> ShutdownResult;
}

// The label on Timeout / NodeDown / DriverGone is the
// RpcEnvelope's diagnostic call label, threaded through so a
// wrapping error type's From<DriveError<_>> impl can name the
// failed call (mirrors erly-rpc-blocking's from_node_down(label)
// threading). Adapter carries the typed transport source.
#[derive(Debug, thiserror::Error)]
pub enum DriveError<E: std::error::Error + 'static> {
    #[error("rpc {label} timed out after {timeout:?}")]
    Timeout { label: &'static str, timeout: Duration },
    #[error("peer node went down during {label}: {reason:?}")]
    NodeDown { label: &'static str, reason: ClosedReason },
    #[error("adapter error")]
    Adapter(#[source] E),
    #[error("driver task ended unexpectedly during {label}")]
    DriverGone { label: &'static str },
}
```

### Configuration

```rust
pub struct DriverConfig {
    /// Maximum `Rpc` auto-reply messages drained per step()
    /// call. Bounds time spent draining the auto-reply queue
    /// (e.g. `noproc` MONITOR_P_EXIT answers) before yielding
    /// back to command intake. Default: 64. Caller `rpc:call`
    /// requests are NOT governed by this budget -- they go
    /// straight to the wire in `issue_call`.
    pub max_outbound_per_step: usize,
    /// How proactively step() cleans up pending entries whose
    /// oneshot::Receiver has been dropped. Scanning every step
    /// is O(pending); a peer with many in-flight calls
    /// (multi-pending) pays that cost on every iteration.
    /// Default: ProactiveCancel::OnDispatch -- check the
    /// specific waker when its reply arrives. Use
    /// ProactiveCancel::EveryNthStep(N) to sweep periodically
    /// or ProactiveCancel::Off to defer cleanup until cancel
    /// or shutdown.
    pub proactive_cancel: ProactiveCancel,
}

pub enum ProactiveCancel {
    /// Check waker.is_closed() only when the waker would be
    /// fired (on reply dispatch). O(1) per dispatch; tombstones
    /// linger on Rpc until cancel/shutdown for never-replied
    /// cancelled calls.
    OnDispatch,
    /// Sweep every Nth step() call. O(pending) per sweep,
    /// O(pending/N) amortized.
    EveryNthStep(NonZeroUsize),
    /// Never proactively scan. Tombstones cleared only on
    /// explicit cancel or shutdown.
    Off,
}
```

### What's in v0.1

- `AsyncRpcDriver<A>` with `step()` semantics.
- Bounded outbound drain per step (configurable).
- Proactive cancellation on dropped oneshot receivers.
- `AsyncClient<A, E>` standalone wrapper (spawns own task).
- Cancel-on-timeout pattern (matches `erly-rpc-blocking`).
- Reply correlation via `erly-rpc`'s existing
  `Rpc::poll(id) -> Status`, which reads-and-removes the pending
  entry: a `Ready` entry is consumed on read, so a second `poll`
  of the same id returns `Unknown`. The async driver dispatches
  the waker on the same read; no separate `take_status` helper
  is needed (the blocking driver uses the same `poll(id)`).

### What's in v0.2

- `erpc_call` / `erpc_call_with_timeout` /
  `erpc_call_with_options` / `erpc_call_with_options_and_timeout`
  on `AsyncClient`, delegating to `Rpc::erpc_call_with_options`
  (modern `spawn_request` path) via the new
  `DriverCmd::IssueErpcCall` arm.
- `erpc_cast` on `AsyncClient`, fire-and-forget via
  `Rpc::erpc_cast` and the new `DriverCmd::IssueErpcCast` arm.
- `AsyncRpcDriver::issue_erpc_call` / `issue_erpc_cast`
  primitives hosting-side callers can compose into their own
  select loops.
- `CallOutcome::SpawnNotNegotiated` and
  `DriveError::SpawnNotNegotiated { label }` so the wrapper
  error type can carry the spawn-not-negotiated failure without
  stringifying.
- `CastFailure` enum for the cast command's send outcome.
- Re-export of `ErpcOptions`, `ErpcReply`, and
  `SpawnNotNegotiated` from the crate root so callers of the
  erpc family do not need a direct `erly-rpc` dep to name the
  types.

Tracing is intentionally absent: ADR 0028 permits tracing only
at the pool tier and above, and `erly-rpc-tokio` is below it.

### Out of scope

#### Out-of-domain
- **State machine logic.** Stays in sans-io `erly-rpc`.
- **Blocking driver.** In `erly-rpc-blocking`.

#### Deferred
- **`erpc_multicall` / `erpc_send_request` + `wait_response` +
  `check_response` families.** Larger surfaces; not demanded by
  the consumer (dreamvm's `dist_storm`) that motivated the
  single-call `erpc_call` / `erpc_cast` addition in v0.2.
  Deferred until a caller needs them.
- **Multi-pending stress test (100 concurrent `run_rpc`).** The
  current `MockAsyncAdapter` captures one alias at a time (single-
  slot); exercising 100 independent concurrent calls requires a
  multi-slot async mock not yet in `erly-otp-harness`. The
  sequential multi-pending path is already exercised by
  `multi_pending_resolves_independently`. Deferred until the
  harness gains a multi-slot async mode.
- **Backpressure / bounded-drain responsiveness test.** Verifying
  that `max_outbound_per_step` keeps command-intake responsive
  under a large outbound burst requires a slow async adapter (one
  whose `send` yields without immediately returning). The current
  harness has no rate-limited async mock mode. Deferred until
  `erly-otp-harness` gains a yielding-send adapter.
- **`step()` polling cadence / explicit `poll` timeout.** Whether
  `step()` should impose its own timeout around `adapter.poll()`
  via `tokio::time::sleep`. Idle waiting is parked-task-cheap on
  tokio; defer until first caller complains.

## Definition of done

- [x] `just preflight` passes.
- [x] Layer 5 in xtask layer map.
- [x] Correctness pinned by the sibling-equivalence oracle in
  `erly-erldist-tokio` (blocking and tokio adapters against the
  same live OTP peer) and the `erly-rpc`-backed unit tests for
  the drive-loop and cancellation paths.
- [x] Sibling-equivalence tests vs `erly-rpc-blocking::drive`:
  same inputs produce same outputs.
- [x] Cancellation-safety tests on all async methods.
- [x] Driver-panic isolation test: panic the driver task;
  outstanding oneshot receivers resolve to `DriveError::
  DriverGone`.
- [ ] Multi-pending stress test: 100 concurrent `run_rpc`
  calls; replies dispatch correctly via alias / spawn
  indices. **Deferred** (see Out of scope / Deferred above).
- [ ] Backpressure test: drive outbound at higher rate than
  adapter can send; verify command intake stays responsive
  due to bounded drain. **Deferred** (see Out of scope /
  Deferred above).

## Trust model

Trusts the configured adapter; same as `erly-rpc-blocking`.

## Test strategy

- Sibling-equivalence vs blocking driver per ADR 0016.
- Property tests for multi-pending dispatch correctness.
- Cancellation-safety at each await point.
- Driver-panic / adapter-error propagation.
- No ADR-0008 differential oracle, and not via a carve-out:
  ADR 0008 governs format and protocol crates, and this crate
  is neither. It encodes nothing and decodes nothing -- it
  drives `erly-rpc`'s state machine (whose wire-envelope shapes
  are pinned by `erly-rpc`'s own oracle) and threads
  already-decoded reply `Term`s through. There is no wire
  surface of its own to pin, so ADR 0008 does not apply.
  Live OTP differential coverage is provided at the stack
  level by `erly-erldist-tokio`'s `sibling_equivalence_oracle`
  test (blocking and tokio adapters against the same live OTP
  peer); a dedicated per-driver realotp test is not required
  here.

## Performance budget

- Per-step latency dominated by adapter.poll() + codec event
  processing.
- Per-`run_rpc` latency: oneshot allocation + driver dispatch
  + round trip + waker fire. Single-digit microseconds plus
  the codec/wire round trip.
- Multi-pending: scales linearly with number of pending
  wakers (HashMap lookup); no contention for cross-pending
  resolution.

## Runtime stance

Tokio multi-thread. `AsyncAdapter` is `Send`-bounded;
`Rpc::Send` verified at compile time via
`static_assertions::assert_impl_all!(Rpc: Send)`.

## Dependencies

- `erly-rpc` (sans-io state machine)
- `erly-erldist` (AsyncAdapter trait)
- `erly-etf` (Term)
- `erly-symbols` (identity)
- `tokio` (`sync`, `time`, `rt`, `macros`)
- `thiserror`

## Notes on shape

Direct sibling of `erly-rpc-blocking`. The state machine
crate `erly-rpc` is shared; this crate adds the async
driver pieces.

There is no `DriverCmd::WithAdapter` variant and no
`AsyncRpcDriver::register` method. `erly-dist-pool-tokio`'s
`with_peer` (which hands `(&mut A, &mut Rpc)` to a user
closure) does NOT route through this driver: the pool's
`PeerActor` holds the adapter and `Rpc` directly and inlines
its own `step` equivalent, because `AsyncRpcDriver`'s fields
are private and cannot be borrowed out of an externally-owned
driver. The standalone path (`AsyncClient` / `drive_loop`)
issues calls via `DriverCmd::IssueCall`; the pool path owns
its own actor loop. Caller `rpc:call` requests are put on the
wire inside `issue_call` before the `PendingId` is returned,
so a caller's per-call timeout starts only after the request
is on the wire (OTP `gen:call` starts its deadline only after
sending).
