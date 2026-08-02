# erly-process-info-tokio

Status: ready
Release: v0.1
Layer: 5 (depends on `erly-process-info`, `erly-symbols`,
`erly-etf`, `erly-rpc`, `erly-rpc-tokio`, `erly-erldist`,
`erly-erldist-tokio`)
Peer-OTP: 26.0+ (inherits from `erly-process-info`)

## What this crate is

The async tokio client half of ADR 0017's sans-io / -tokio pair for
`erlang:process_info/1,2`, `erlang:processes/0`, and the `save_calls`
form of `erlang:process_flag/3`. The async counterpart
of `erly-process-info-blocking`; pairs with `erly-process-info` (the
sans-io codec, layer 4). This crate owns the async connection-driving
wrapper:

- `ProcessInfoTokioClient<A: AsyncAdapter + Send + 'static>` -- a
  connection-owning async client generic over the
  `erly_erldist::AsyncAdapter` trait (re-exported from `erly-erldist`).
- `ProcessInfoTokioClient::connect(local, peer, cookie, options).await` --
  performs the EPMD lookup + dist handshake via `erly_erldist_tokio::connect`,
  synthesises the local-caller identity for the RPC state machine, and spawns
  the inner `AsyncClient` driver task. The **standalone** constructor per
  ADR 0022; fabricates a `self_pid`.
- `ProcessInfoTokioClient::with_adapter(adapter, rpc, peer_info)` --
  ADR-0024 constructor for sharing an adapter across BIF families or
  wiring a non-default transport (TLS, bespoke); also backs
  `MockAsyncAdapter` unit tests.
- Four typed async methods (`info`, `info_items`, `list_processes`,
  `process_flag_save_calls`) each encoding via the sans-io sibling's
  encoder, driving the RPC round trip via `AsyncClient::run_rpc`, and
  decoding via the sibling's decoder. `info` and `info_items` take an
  owned target pid so `list_processes().into_iter()` can feed a sweep
  without cloning each identity.
- `ProcessInfoTokioClientError` -- the async error type, mirroring the
  blocking sibling's variants with `DistTokioError` in place of
  `DistBlockingError` and `DriverGone` added for async driver-task
  failure. Implements `From<DriveError<A::Error>>` and
  `From<ProcessInfoError>`.
- **Node-bound construction** lives on `erly-node-tokio` (layer 7)
  per ADR 0025; the layer rule blocks this crate (layer 5) from
  depending on the node crate. The shipped entry point is
  `erly_node_tokio::Node::start_process_info_tokio`.

Per ADR 0017, the sans-io codec is `erly-process-info`. The blocking
alternative is `erly-process-info-blocking`.

Reference: `erts/preloaded/src/erlang.erl:5573-5601, 8684`
(`process_info/1` at 5573, `processes/0` at 5598, `process_info/2` at 8684).

## Scope

This crate adds nothing to the BIF coverage that `erly-process-info`
does not already provide -- it is the async I/O adapter for the codec,
no more. The full BIF coverage, behavioural guarantees, type rationale,
and test strategy live in `docs/crates/erly-process-info.md`.

What this crate adds on top of the codec:

### Public surface

```text
pub struct ProcessInfoTokioClient<A: AsyncAdapter + Send + 'static> { .. }

// Standalone constructor.
impl ProcessInfoTokioClient<erly_erldist_tokio::DistConnection> {
    pub async fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, ProcessInfoTokioClientError>;
}

impl<A: AsyncAdapter + Send + 'static> ProcessInfoTokioClient<A> {
    // ADR-0024 constructor: adapter sharing / non-default transport;
    // also backs MockAsyncAdapter tests.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self;

    pub fn rpc_timeout(&self) -> Duration;
    pub fn set_rpc_timeout(&mut self, timeout: Duration);
    pub fn peer(&self) -> &PeerInfo;
    pub async fn close(self);

    pub async fn info(
        &self, pid: Pid,
    ) -> Result<Option<ProcessInfo>, ProcessInfoTokioClientError>;

    pub async fn info_items(
        &self, pid: Pid, items: &[Item],
    ) -> Result<Option<ProcessInfo>, ProcessInfoTokioClientError>;

    pub async fn list_processes(
        &self,
    ) -> Result<Vec<Pid>, ProcessInfoTokioClientError>;

    pub async fn process_flag_save_calls(
        &self, pid: Pid, n: u16,
    ) -> Result<u16, ProcessInfoTokioClientError>;
}
```

### Error type

```text
pub enum ProcessInfoTokioClientError {
    Connect(erly_erldist_tokio::DistTokioError),
    Adapter(Box<dyn StdError + Send + Sync>),
    BadRpc { call: &'static str, reason: Box<Term> },
    UnexpectedReply { call: &'static str, term: Box<Term> },
    DecodeItem { call: &'static str, item: Item, got: TermDescription },
    SpawnNotNegotiated(erly_rpc::SpawnNotNegotiated),
    RpcTimeout { call: &'static str },
    NodeDown { call: &'static str, reason: erly_rpc_tokio::ClosedReason },
    ZeroCreation(erly_rpc::ZeroCreation),
    DriverGone { call: &'static str },
}
```

`From<DriveError<E>>` maps `Timeout` -> `RpcTimeout`, `NodeDown` ->
`NodeDown`, `Adapter(e)` -> `Adapter(Box::new(e))`, `DriverGone` ->
`DriverGone`, `SpawnNotNegotiated` -> `SpawnNotNegotiated`.
`From<ProcessInfoError>` lifts `BadRpc`, `UnexpectedReply`,
and `DecodeItem` verbatim so codec errors `?`-propagate through the live
methods. `SpawnNotNegotiated`: an erpc entry point was invoked against
an `Rpc` built with `spawn_negotiated = false`; construct the `Rpc` via
`Rpc::new(local, true)` only when the adapter's `negotiated_flags()`
contains `DFlag::Spawn`.

### Re-exports

The crate re-exports all typed shapes from `erly-process-info` (`Item`,
`ProcessInfo`, `ProcessInfoError`, `TermDescription`, and the sub-shapes
`BinaryRef`, `DictionaryEntry`, `GarbageCollection`, `LastCall`, `LastCalls`,
`LinkTarget`, `MaxHeapSize`, `MessageQueueData`, `Mfa`, `MfaLocation`,
`MonitorBy`, `MonitorTarget`, `ProcessPriority`, `ProcessStatus`,
`StackFrame`, `StackFrameArity`, `Suspending`) so client callers do not
need a second dep to name these types. `RpcEnvelope` is not among them:
it is the encoders' return type and appears in no signature of this
crate.

### Re-exports

Every workspace type this crate's public surface hands a caller is
nameable from the crate root -- including the types reachable one
step further in, as a public field or variant payload of a type the
client itself hands over -- so nobody needs a second dependency to
spell something they were given (`cargo xtask check-reexports`
enforces the first step of that; the second is reviewed).

- The `erly-process-info` typed shapes, including `LastCall` -- the
  payload of `LastCalls::Enabled`, so matching the entries out of a
  `last_calls` result this crate returns needs it.
- `ConnectOptions`, `DistTokioError` (from `erly-erldist-tokio`) --
  `DistTokioError` is the `Connect` error payload; `ConnectOptions` is a
  `connect` argument.
- `Term` (from `erly-etf`) -- the term type this crate's public signatures
  take and return.
- `Rpc`, `ZeroCreation` (from `erly-rpc`) -- `Rpc` is the `with_adapter`
  argument; `ZeroCreation` is an error-variant payload.
- `NodeName`, `Pid` (from `erly-symbols`) -- the identity types this
  crate's public signatures take and return.

## Out of scope

### Out of domain

- **Sans-io codec.** Encoders, decoders, typed shapes, `Item`, and the
  codec error type live in `erly-process-info`.
- **Blocking surface.** Lives in `erly-process-info-blocking`.
- **Wire-format hardening / DoS resistance.** Per the trust model: this
  crate trusts its peer is cookie-authenticated.
- **Connection pooling.** Out of domain; compose with
  `erly-dist-pool-tokio`.
- **TLS transport.** Out of domain; pass a TLS adapter via `with_adapter`
  or compose at the pool tier.
- **Node-bound construction** (`Node::start_process_info_tokio`).
  Belongs on `erly-node-tokio` (layer 7) per the layer rule; this
  crate is layer 5 and cannot depend on the node crate. The Node method is
  shipped for callers that need a real local pid and shared peer connection.

### Deferred (with engineering reason)

- **Streaming `list_processes`.** Same deferral as the blocking
  sibling: `erlang:processes_iterator/0` was introduced in OTP 28.0;
  the supported peer-OTP floor is 26+. Calling a BIF absent on the
  peer surfaces as a `badrpc` shape that varies by OTP version.
  Unblocks when the peer floor moves to 28+.

## Definition of done for v0.1

- `info`, `info_items`, `list_processes`, `process_flag_save_calls`
  work end-to-end through the async drive loop using
  `MockAsyncAdapter`.
- `adapter_send_error_surfaces_as_node_down` confirms that a failing
  adapter surfaces as `NodeDown` in the async tier; the underlying
  drain-waker mechanism is tested in `erly-rpc-tokio`.
- `BadRpc` detection: `list_processes_badrpc_surfaces_bad_rpc` confirms
  `{badrpc, Reason}` surfaces as `ProcessInfoTokioClientError::BadRpc`.
- `From<ProcessInfoError>` lifts each codec variant into the matching
  live variant; covered by `from_process_info_error_lifts_bad_rpc`.
- `From<DriveError<E>>` covers `Timeout` and `NodeDown`; unit tests in
  `src/error.rs`.
- `ProcessInfoTokioClientError` display tests confirm call names appear
  in formatted output.
- Lifecycle tests cover ordered reuse, decode-error recovery, and clean
  driver shutdown.
- Real-OTP tests exercise all four methods, including restoring
  `save_calls` and the non-local-pid error.
- Zero-creation tests prove invalid local identity is rejected before
  network I/O.
- All five workspace gates green.

## Trust model

Inherits from `erly-erldist-tokio`'s peer model: cookie-authenticated
handshake. Decode errors from the codec surface as typed
`ProcessInfoTokioClientError` variants, not panics.

## Performance budget

Per-call overhead dominated by the underlying async RPC round trip.
Crate-local work (async drive loop + codec dispatch) is microseconds.
Benchmarks deferred-with-trigger per ADR 0015 (same trigger as the
blocking sibling: a cluster-of-thousands workload that bottlenecks on
per-process decode).

## Test strategy

- **Mock-adapter tests** (`tests/reply_unwrapping.rs`): drive each async
  method through `erly_otp_harness::mock_async::MockAsyncAdapter`; assert
  happy-path reply envelopes (`info` undefined -> `None`, `info_items`
  status subset -> decoded `ProcessInfo` and `undefined` -> `None`,
  `list_processes` pid list, empty list, `process_flag_save_calls`
  integer reply -> previous value), live-only failure paths
  (`NodeDown` on adapter send error, `BadRpc` detection including
  `process_flag_save_calls`'s non-local-pid path), and `NodeDown`
  display.
- **Unit tests** (`src/error.rs`): `From<DriveError<E>>` and
  `From<ProcessInfoError>` conversions; display assertions for each
  error variant.
- **Lifecycle tests** (`tests/lifecycle.rs`): ordered sequential calls,
  connection reuse after decode failure, and clean shutdown with no
  extra RPC.
- **Real-OTP integration** (`tests/realotp.rs`): all async methods run
  through a real distribution connection against the pinned OTP,
  including mutation restoration and `BadRpc`.
- **Identity guard** (`tests/zero_creation.rs`): zero creation fails
  before network I/O.

## ADR-0008 oracle posture

**N/A** -- adapter carve-out (ADR 0016). This crate is an adapter
wrapper over `erly-process-info`; it introduces no new wire decoding
or independent decision rules. Format correctness is established by
`erly-process-info`'s oracle; this crate's async mock suite verifies
the drive-loop and error-surfacing plumbing.

## Runtime stance

Tokio. Requires a tokio runtime; the inner `AsyncClient` spawns a driver
task via `tokio::spawn` on construction. `Send` (the inner `AsyncClient`
is `Send`); `!Sync` (the `AsyncClient` uses `&self` for `run_rpc` but
the per-call correlation state is lock-free; concurrent calls from
multiple threads require wrapping in `Arc<tokio::sync::Mutex<...>>`).

## Open questions

None at v0.1.

## Notes on design choices

- **`DriverGone` variant added over the blocking sibling's shape.** The
  async `AsyncClient` driver task can exit independently (panic, drop).
  `DriverGone { call }` names this failure shape explicitly rather than
  collapsing it into `NodeDown` or `Adapter`.
- **`with_adapter` as the ADR-0024 non-default-transport constructor.**
  The async path requires a spawnable adapter; `connect` covers the
  default plaintext transport, while `with_adapter` is the first-class
  entry point for sharing an authenticated adapter across BIF families
  or wiring TLS / bespoke transports (and the constructor the
  `MockAsyncAdapter`-backed lifecycle tests drive).
- **`Adapter(Box<dyn StdError + Send + Sync>)` over a typed inner.**
  `AsyncAdapter::Error` is generic; boxing preserves the typed source
  chain without forcing a bound onto `ProcessInfoTokioClientError` itself.
  Per resilience discipline (`docs/stewardship/resilience.md`), the source
  is preserved via `Box<dyn Error>` rather than stringified.
