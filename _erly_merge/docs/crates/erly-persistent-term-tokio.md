# erly-persistent-term-tokio

Status: ready
Release: v0.1
Layer: 5 (depends on `erly-persistent-term`, `erly-symbols`, `erly-etf`,
`erly-rpc`, `erly-rpc-tokio`, `erly-erldist`, `erly-erldist-tokio`)
Peer-OTP: 26.0+ (inherits from `erly-persistent-term`)

## What this crate is

The async tokio client half of ADR 0017's sans-io / -tokio pair for the OTP
`persistent_term` query surface. The async counterpart of
`erly-persistent-term-blocking`; pairs with `erly-persistent-term` (the
sans-io codec, layer 4). This crate owns the async connection-driving wrapper:

- `PersistentTermTokioClient<A: AsyncAdapter>` -- a connection-owning async
  client generic over the `erly_erldist::AsyncAdapter` trait (re-exported via
  `erly-erldist`).
- `PersistentTermTokioClient::connect(local, peer, cookie, options).await` --
  performs the EPMD lookup + dist handshake via `erly-erldist-tokio`, then
  synthesises the local caller identity. Spawns an `AsyncClient` driver task.
  The **standalone** constructor per ADR 0022; fabricates a `self_pid`.
- `PersistentTermTokioClient::with_adapter(adapter, rpc, peer_info)` --
  ADR-0024 constructor for sharing an adapter across BIF families or
  wiring a non-default transport (TLS, bespoke); also backs
  `MockAsyncAdapter` unit tests.
- Six async methods, one per BIF (`get_all`, `get`, `get_with_default`,
  `info`, `put`, `erase`), each encoding via the sans-io sibling's encoders,
  awaiting the RPC round trip via `AsyncClient`, and decoding the reply via
  the sibling's decoders.
- `PersistentTermTokioClientError` -- the async error type, mirroring the
  blocking sibling's variants with `DistTokioError` in place of
  `DistBlockingError` and `DriverGone` added for async driver-task failure.
  Implements `From<DriveError<A::Error>>` so `AsyncClient` can propagate
  drive-loop errors without knowing the concrete error type.
- `close()` -- graceful async shutdown of the driver task; equivalent to drop
  but callers can await the clean exit.

Per ADR 0017, the sans-io codec is `erly-persistent-term`. Tool builders
that want only the encoders / decoders without the I/O stack compose against
that crate directly. The blocking alternative is
`erly-persistent-term-blocking`.

This crate is the tokio client of the `erly-persistent-term` capability
triplet (ADR 0029). All three share the same wire shape and method names.

See `docs/stewardship/capability-family-shape.md` for the cross-crate shape
conventions (entry points, BadRpc lifting, group-leader handling, test strategy).

Reference: `erts/preloaded/src/persistent_term.erl`.

## Identity sources

Per ADR 0022, every client-style crate that synthesises caller identity
exposes two constructors -- one for the **standalone** shape (no node crate
present; identity is fabricated) and one for the **Node-bound** shape (the
hosting node's `ProcessRegistry` is the source of truth for the local pid).

- **Standalone** (`PersistentTermTokioClient::connect`). Synthesises a
  fabricated `self_pid` against the supplied `LocalCaller`. The pid is never
  registered with any peer, serves only as the originator-slot value the wire
  format demands, and inherits the `block_call` Gleader divergence (see
  `docs/by-design.md`). Mode-A initiator-only callers with no
  `erly-node-tokio` use this path.

- **Node-bound** (`Node::start_persistent_term_tokio`, hosted on
  `erly-node-tokio` per ADR 0025). The layer rule (this crate is
  layer 5; `erly-node-tokio` is layer 7) prevents the Node-bound constructor
  from living here.

The two constructors share the rest of the public surface; the typed BIF
methods and the error type are identical on either path.

## Scope

This crate adds nothing to the BIF family that `erly-persistent-term` does
not already cover -- it is the async I/O adapter for the codec, no more. The
full BIF coverage, behavioural guarantees, type rationale, performance budget,
test strategy, and design notes live in `docs/crates/erly-persistent-term.md`.
That content is deliberately not duplicated here; the codec doc is the
authority.

What this crate adds on top of the codec:

- The `PersistentTermTokioClient` type with `connect`, `with_adapter`, and
  `close`.
- Per-client RPC timeout accessors: `rpc_timeout() -> Duration`
  and `set_rpc_timeout(Duration)` (default 5 s; applies to every async method).
- The async methods that drive each BIF round trip through an `AsyncAdapter`.
- `PersistentTermTokioClientError` with ten variants: `Connect`, `Adapter`,
  `BadRpc`, `UnexpectedReply`, `MissingInfoKey`, `SpawnNotNegotiated`,
  `RpcTimeout`, `NodeDown`, `ZeroCreation`, `DriverGone`. `SpawnNotNegotiated`
  and `DriverGone` are async-only, mapped from `DriveError`; the blocking
  sibling also carries `RpcTimeout`, `NodeDown`, and `ZeroCreation` (it lacks
  `SpawnNotNegotiated` and `DriverGone`, having no `DriveError`-driven async
  RPC state machine).
- `From<DriveError<A::Error>>` required by `AsyncClient`.
- `From<PersistentTermError>` so codec errors flatten naturally via `?`.
- Re-exports of the codec's typed shapes so tokio-client callers do not
  need a second dep to name codec types (per ADR 0017's API-stability
  commitment). The codec's `encode_*` / `parse_*` functions are not
  re-exported.

### Re-exports

Every workspace type this crate's public surface hands a caller is
nameable from the crate root, so nobody needs a second dependency to
spell something they were given (enforced by
`cargo xtask check-reexports`).

- `ConnectOptions`, `DistTokioError` (from `erly-erldist-tokio`) --
  `DistTokioError` is the `Connect` error payload; `ConnectOptions` is a
  `connect` argument.
- `Term` (from `erly-etf`) -- the term type this crate's public signatures
  take and return.
- `Rpc`, `ZeroCreation` (from `erly-rpc`) -- `Rpc` is the `with_adapter`
  argument; `ZeroCreation` is an error-variant payload.
- `NodeName` (from `erly-symbols`) -- the identity type this crate's
  public signatures take and return.

## Out of scope

### Out of domain

- **Sans-io codec.** Encoders, decoders, typed shapes, and the codec error
  type all live in `erly-persistent-term`. Adding any of those here would
  re-introduce the conflation ADR 0017 split apart.
- **Wire-format hardening / DoS resistance.** This crate trusts its peer is
  cookie-authenticated. Adversarial-input handling is not a goal.
- **Blocking runtime.** Handled by the sibling crate
  `erly-persistent-term-blocking` per ADR 0029. This crate is tokio-only.

### Deferred (with engineering reason)

- **Connection re-use across multiple BIF families.** A shared-connection
  abstraction earns its place when a caller surfaces multi-wrapper
  composition; not earned at v0.1.

## Definition of done for v0.1

- All methods (`get_all`, `get`, `get_with_default`, `info`, `put`,
  `put_new`, `erase`) implemented and wired from encode through
  `AsyncClient::run_rpc` to decode.
- `MockAsyncAdapter`-backed reply-unwrapping tests (`tests/reply_unwrapping.rs`)
  cover:
  - Happy path for each BIF.
  - `get/1` absent: `{badrpc, {'EXIT', {badarg, _}}}` -> `Ok(None)`.
  - `BadRpc`: `{badrpc, nodedown}` shape surfaces as `BadRpc` for `get_all`
    and `get`.
  - `UnexpectedReply`: non-list reply for `get_all`, non-map reply for `info`,
    missing `count` key for `info`.
  - `NodeDown`: `MockAsyncAdapter::failing()` surfaces adapter send failure
    as `NodeDown` (async waker-drain path).
  - Display assertions for `NodeDown` and `RpcTimeout`.
- Error-type unit tests (`src/error.rs`) cover `From<DriveError<E>>` mapping
  for `Timeout`, `NodeDown`, and `Adapter`; `From<PersistentTermError>`
  flattening for `UnexpectedReply` and `MissingInfoKey`; display assertions.
- Lifecycle tests cover ordered reuse, decode-error recovery, and clean
  driver shutdown.
- Real-OTP tests exercise all BIF methods through the async adapter.
- Zero-creation tests prove invalid local identity is rejected before
  network I/O.
- All five workspace gates green.
- Scope-doc Status = `ready (v0.1)`.

## Trust model

Inherits from `erly-erldist-tokio`'s peer model: the peer has presented a
valid cookie at handshake time. Same posture as the rest of the live-node
tokio client family.

## Performance budget

Per-call overhead dominated by the underlying async RPC round trip
(sub-millisecond on loopback, tens of milliseconds on a typical LAN).
Crate-local work -- envelope construction (sans-io sibling) + decode (sans-io
sibling) + async drive loop (this crate) -- is microseconds. Benchmarks not
earned (deferred-with-trigger per ADR 0015).

## Test strategy

- **MockAsyncAdapter reply-unwrapping tests** (`tests/reply_unwrapping.rs`):
  drive each async method through `erly_otp_harness::mock_async::MockAsyncAdapter`
  with canned replies; assert happy paths, absent-key `None`, `BadRpc`,
  `UnexpectedReply`, `NodeDown`, and display strings. Pure decoder edge-cases
  live in `erly-persistent-term::tests::decoding`; this crate covers the
  async-driven surface.
- **Error-type unit tests** (`src/error.rs`): verify `From<DriveError<E>>`
  and `From<PersistentTermError>` conversions inline; no real adapter needed.
- **Lifecycle tests** (`tests/lifecycle.rs`): ordered sequential calls,
  connection reuse after decode failure, and clean shutdown with no
  extra RPC.
- **Real-OTP tests** (`tests/realotp.rs`): exercise all query and
  mutation methods through a real async distribution connection,
  erasing the inserted key before shutdown.
- **Identity guard** (`tests/zero_creation.rs`): zero creation fails
  before network I/O.
- **Oracle posture**: N/A per ADR 0016 (adapter-crate oracle carve-out). This
  crate introduces no new wire decoding -- it is a thin async driver over the
  same codec as `erly-persistent-term-blocking`. The differential fixture
  remains owned by `erly-persistent-term`; this adapter also carries a live
  connection test for its own async drive path.

## Runtime stance

Tokio async. The `connect` constructor spawns an `AsyncClient` driver task
via `erly-rpc-tokio::AsyncClient::spawn`; all BIF methods are `async fn` that
`await` the drive loop's reply channel. `PersistentTermTokioClient` is `Send`
(all fields are `Send`; no `Rc`, no `RefCell`); methods take `&self` so shared
access across tasks does not require `Mutex`.

## Notes on design choices

- **`DriverGone` variant.** The blocking sibling has no `DriverGone`; the
  blocking drive loop is synchronous and the caller is always in the
  stack frame. The tokio sibling spawns an independent driver task; if that
  task exits unexpectedly while a call is in flight the reply channel closes.
  `DriverGone` surfaces this case distinctly from `NodeDown` (which signals
  the dist channel went down) and `Adapter` (which signals a mid-call I/O
  error). The variant carries the call label for diagnostics.
- **`SpawnNotNegotiated` variant.** `DriveError::SpawnNotNegotiated` fires
  when an erpc entry point is invoked against an `Rpc` built with
  `spawn_negotiated = false` (erpc requires `DFLAG_SPAWN` negotiated at
  the dist handshake). It is a distinct fault from `DriverGone` -- a dead
  driver task -- and is not folded into it; the fix for
  `SpawnNotNegotiated` is `Rpc::new(local, true)`, not investigating a
  crashed task.
- **Connection-owning, not borrowing.** Same call as the rest of the
  live-node tokio client family. v0.1 keeps the connection-owning shape for
  symmetry with the blocking sibling.
- **Error wrapping over flattening.** `PersistentTermTokioClientError` mirrors
  the codec's `PersistentTermError` variants verbatim (`BadRpc`,
  `UnexpectedReply`, `MissingInfoKey`) rather than carrying a
  `Codec(PersistentTermError)` wrapper. `From<PersistentTermError>` flattens
  at the boundary so call sites use `?` naturally.
- **Adapter-owned real-OTP smoke coverage.** The differential oracle remains
  in the sans-io codec, while this crate validates that its independent async
  connect and drive path reaches a real OTP node.
- **Re-exporting codec surface.** `lib.rs` re-exports the sans-io codec's
  public functions and types so tokio callers do not need a separate
  `erly-persistent-term` dep. Per ADR 0017's API-stability commitment and
  consistent with other Wave 4 tokio siblings.

## Cross-references

Foundation primitives this tokio crate composes with:

- **AsyncAdapter trait.** Canonical at `erly-erldist`; concrete impl in
  `erly-erldist-tokio::DistConnection` (plaintext). Pass a TLS adapter via
  `with_adapter` for encrypted transports.
- **Multi-peer.** Drive multiple `PersistentTermTokioClient` instances from a
  `erly-dist-pool-tokio::Pool` for cluster-wide config-snapshot scans.
- **Discovery + fan-out.** `erly-cluster-strategy` for peer discovery;
  `erly-cluster-fanout` for "snapshot every cluster member's persistent
  terms at once."
- **Blocking sibling.** `erly-persistent-term-blocking` for synchronous use
  cases; same method names and wire logic.
