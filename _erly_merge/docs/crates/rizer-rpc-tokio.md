# rizer-rpc-tokio

Status: anticipated (Wave 2 of the concurrency buildout)
Release: v0.1
Layer: 5
Peer-OTP: not directly applicable (driver tier)

## What this crate is

Async RPC driver tier. Provides the per-peer driver
primitives consumed by `rizer-dist-pool-tokio`,
`rizer-node-tokio`, and the `rizer-X-tokio` capability
clients. Wraps the sans-io `rizer-rpc::Rpc` state machine
in an async-shaped driver that interleaves adapter polling,
event processing, outbound sending, and per-pending reply
correlation.

Sibling of `rizer-rpc-blocking`. The `Rpc` state machine
itself stays sans-io in `rizer-rpc`; this crate adds the
async driver and a thin `AsyncClient<A, E>` standalone
wrapper.

## Scope

### Public surface

```rust
pub use rizer_rpc::{Rpc, PendingId, Status, RpcEnvelope};
pub use rizer_erldist::AsyncAdapter;

pub struct AsyncRpcDriver<A: AsyncAdapter> { /* opaque */ }

impl<A: AsyncAdapter> AsyncRpcDriver<A> {
    /// Construct a driver from an adapter and an Rpc state
    /// machine. The driver consumes both; access is via step()
    /// from the host task. Companion `cmd_rx` is the receiver
    /// half of the command channel the host supplies (the host
    /// owns the sender to enqueue work).
    pub fn new(adapter: A, rpc: Rpc) -> Self;

    /// Run one inbound-event cycle plus bounded outbound
    /// sends, then yield. The host (pool / node task) calls
    /// this in a loop interleaved with command intake via
    /// tokio::select!.
    pub async fn step(&mut self) -> StepResult;

    /// Register a pending-call waker. The driver will route
    /// the matching reply to this oneshot when the codec
    /// resolves the PendingId.
    pub fn register(
        &mut self,
        pending_id: PendingId,
        reply_tx: tokio::sync::oneshot::Sender<Status>,
    );

    /// Enqueue an outbound message. The driver drains the
    /// queue (bounded per step) and forwards via the adapter.
    pub fn enqueue_outbound(&mut self, envelope: RpcEnvelope);

    /// Cancel a pending call: drop the waker and call
    /// Rpc::cancel(id). Idempotent.
    pub fn cancel(&mut self, pending_id: PendingId);

    /// Shutdown: drain pending wakers (each receives a Closed
    /// signal), close the adapter cleanly.
    pub async fn shutdown(self) -> Result<(), A::Error>;

    // Internal-only: the per-peer task owning the driver
    // accesses adapter and rpc between step() iterations.
    // Public API exposes this access via the host (pool's
    // with_peer closure receives &mut A, &mut Rpc directly,
    // routed via the driver task's cmd channel before/after
    // step() runs). No public parts_mut().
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

/// The shared driver-loop function. Both `AsyncClient` and
/// `rizer-dist-pool-tokio`'s per-peer task call this; defining
/// it once here prevents two copies of the select! loop.
pub async fn drive_loop<A: AsyncAdapter>(
    mut driver: AsyncRpcDriver<A>,
    mut cmd_rx: tokio::sync::mpsc::Receiver<DriverCmd>,
    events_tx: tokio::sync::mpsc::Sender<DriverEvent>,
);

pub enum DriverCmd {
    Call {
        envelope: RpcEnvelope,
        pending_id: PendingId,
        reply_tx: tokio::sync::oneshot::Sender<Status>,
    },
    Cancel { pending_id: PendingId },
    Shutdown,
    // WithAdapter is for the pool's with_peer pattern: the
    // closure runs INLINE on the driver task between steps,
    // accessing adapter and rpc directly. The boxed closure
    // includes its own reply channel.
    WithAdapter(Box<dyn FnOnce(&mut dyn AsyncAdapter, &mut Rpc) + Send>),
}

pub enum DriverEvent {
    Closed { reason: ClosedReason },
    /* internal events for the pool / node host */
}

/// Standalone async client base. Spawns its own driver task
/// via `drive_loop`; consumers who already have a pool / node
/// task should use `drive_loop` directly with their existing
/// task.
///
/// Generic over the consumer's wrapping error type `E`. The
/// per-capability client crates (`rizer-X-tokio`) define their
/// own concrete error enum and pass it as `E`. There is no
/// `BlockingError`-equivalent trait in `rizer-rpc-tokio`; the bound on `E` is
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

    /// Run one RPC round trip with a per-call timeout.
    pub async fn run_rpc(
        &self,
        envelope: RpcEnvelope,
        pending_id: PendingId,
        timeout: Duration,
    ) -> Result<rizer_etf::Term, E>;

    /// Shut down the driver task cleanly.
    pub async fn shutdown(self) -> ShutdownResult;
}

#[derive(Debug, thiserror::Error)]
pub enum DriveError<E: std::error::Error + 'static> {
    #[error("rpc timed out after {0:?}")]
    Timeout(Duration),
    #[error("peer node went down: {0:?}")]
    NodeDown(ClosedReason),
    #[error("adapter error")]
    Adapter(#[source] E),
    #[error("driver task ended unexpectedly")]
    DriverGone,
}
```

### Configuration

```rust
pub struct DriverConfig {
    /// Maximum outbound messages drained per step() call.
    /// Bounds command-intake latency under a large outbound
    /// burst. Default: 64. (An outbound burst during atom-cache
    /// resync or fan_out across one peer can plausibly produce
    /// hundreds of envelopes; 64 drains those without
    /// excessive yielding while keeping cmd intake responsive.)
    pub max_outbound_per_step: usize,
    /// How long step() waits on adapter.poll() before yielding.
    /// Default: 100ms (matches blocking).
    pub poll_slice: Duration,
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
- Tracing instrumentation per ADR 0028.
- Cancel-on-timeout pattern (matches `rizer-rpc-blocking`).
- `Rpc::take_status(id)` added to `rizer-rpc` (the sans-io
  state-machine crate) as a read-and-remove helper distinct
  from the existing `Rpc::poll(id)`:
  - `Rpc::poll(id) -> Status` peeks the status without
    removing the pending entry.
  - `Rpc::take_status(id) -> Status` reads the status AND
    removes the entry. The async driver uses this on reply
    dispatch ("waker fired, entry can be cleaned up");
    blocking consumers continue to use `poll(id)`.

### Out of scope

#### Out-of-domain
- **State machine logic.** Stays in sans-io `rizer-rpc`.
- **Blocking driver.** In `rizer-rpc-blocking`.

#### Deferred
- None at v0.1.

## Definition of done

- [ ] `just preflight` passes.
- [ ] Layer 5 in xtask layer map.
- [ ] Inherits `rizer-rpc`'s ADR 0008 oracle (state machine
  semantics).
- [ ] Sibling-equivalence tests vs `rizer-rpc-blocking::drive`:
  same inputs produce same outputs.
- [ ] Cancellation-safety tests on all async methods.
- [ ] Driver-panic isolation test: panic the driver task;
  outstanding oneshot receivers resolve to `DriveError::
  DriverGone`.
- [ ] Multi-pending stress test: 100 concurrent `run_rpc`
  calls; replies dispatch correctly via alias / spawn
  indices.
- [ ] Backpressure test: drive outbound at higher rate than
  adapter can send; verify command intake stays responsive
  due to bounded drain.

## Trust model

Trusts the configured adapter; same as `rizer-rpc-blocking`.

## Test strategy

- Sibling-equivalence vs blocking driver per ADR 0016.
- Property tests for multi-pending dispatch correctness.
- Cancellation-safety at each await point.
- Driver-panic / adapter-error propagation.
- OtpFixture integration via `rizer-erldist-tokio` adapter.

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

- `rizer-rpc` (sans-io state machine)
- `rizer-erldist` (AsyncAdapter trait)
- `rizer-etf` (Term)
- `rizer-symbols` (identity)
- `tokio` (`sync`, `time`, `task`)
- `tokio-util` (CancellationToken if needed)
- `tracing`
- `thiserror`

## Open questions

1. **`step()` polling cadence vs adapter.poll() timeout**:
   the driver's `step()` calls `adapter.poll().await`. Tokio
   adapters typically use `tcp_stream.readable().await` which
   has no explicit timeout; should `step()` impose one via
   `tokio::select!` with `tokio::time::sleep`? Defer until
   first consumer complains; idle waiting is parked-task-
   cheap on tokio.

## Notes on shape

Direct sibling of `rizer-rpc-blocking`. The state machine
crate `rizer-rpc` is shared; this crate adds the async
driver pieces.
