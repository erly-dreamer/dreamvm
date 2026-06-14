# erly-app-runtime-tokio

Status: ready (v0.1)
Release: v0.1
Layer: 5 (depends on `erly-app-runtime`, `erly-symbols`, `erly-etf`,
`erly-rpc`, `erly-rpc-tokio`, `erly-erldist`, `erly-erldist-tokio`)
Peer-OTP: 26.0+ (inherits from `erly-app-runtime`)

## What this crate is

The async tokio client half of ADR 0017's sans-io / -tokio pair for the OTP
`application` module. The async counterpart of `erly-app-runtime-blocking`;
pairs with `erly-app-runtime` (the sans-io codec, layer 4). This crate owns
the async connection-driving wrapper:

- `AppRuntimeClient<A: AsyncAdapter>` -- a connection-owning async client
  generic over the `erly_erldist::AsyncAdapter` trait.
- `AppRuntimeClient::connect(local, peer, cookie, options).await` -- performs
  the EPMD lookup + dist handshake + local-caller synthesis, returning a
  ready-to-use client. The **standalone** constructor per ADR 0022; fabricates
  a `self_pid`. Spawns an inner `AsyncClient` driver task.
- `AppRuntimeClient::with_adapter(adapter, rpc, peer_info)` -- ADR-0024
  constructor for sharing an adapter across BIF families or wiring a
  non-default transport (TLS, bespoke); also backs `MockAsyncAdapter`
  unit tests.
- `AppRuntimeClient::peer(&self) -> &PeerInfo` -- returns the validated
  remote identity captured at construction.
- `AppRuntimeClient::close(self).await -> ShutdownResult` -- graceful
  shutdown of the background driver task. Unlike the blocking sibling's
  `close(self) -> ()`, the tokio client can report whether the task exited
  cleanly or panicked.
- One typed async method per BIF: `which_applications`,
  `which_applications_with_timeout`, `loaded_applications`, `get_all_env`,
  `get_all_key`, `get_application`, and `get_key`. Each encodes via the
  sans-io sibling's encoder, drives the async RPC round trip via
  `AsyncClient::run_rpc`, and decodes the reply via the sibling's decoder.
- `AppRuntimeClientError` -- the async error type, mirroring the blocking
  sibling's variants with `DistTokioError` in place of `DistBlockingError`
  and `DriverGone` added for async driver-task failure. Implements
  `From<DriveError<A::Error>>` and `From<AppRuntimeError>`.

Per ADR 0017, the sans-io codec is `erly-app-runtime`. The blocking
alternative is `erly-app-runtime-blocking`.

Reference: `lib/kernel/src/application.erl`.

## In scope

- `AppRuntimeClient<A: AsyncAdapter>` with the same BIF surface as the
  blocking sibling (`which_applications`, `which_applications_with_timeout`,
  `loaded_applications`, `get_all_env`, `get_all_key`, `get_application`,
  `get_key`).
- Per-client RPC timeout accessors: `rpc_timeout() -> Duration`
  and `set_rpc_timeout(Duration)` (default 5 s; applies to every async method).
- `peer(&self) -> &PeerInfo` and `close(self).await -> ShutdownResult`.
- Async connect via `erly-erldist-tokio`.
- `AppRuntimeClientError` with `From<DriveError<A::Error>>` and
  `From<AppRuntimeError>`.
- `MockAsyncAdapter`-backed unit tests mirroring the blocking sibling's
  `reply_unwrapping.rs` test file.

## Out of scope

### Out of domain

- **Node-bound construction** -- deferred to `erly-node-tokio` (Wave 6),
  same reason as the blocking sibling: the layer rule prevents this crate
  (layer 5) from depending on the node crate (layer 7).
- **Differential oracle** -- not applicable; this is an adapter-crate
  per ADR 0016 (adapter-crate oracle carve-out); the wire-format oracle
  is owned by `erly-app-runtime`.
- **Connection pooling** -- out of domain; compose with `erly-dist-pool-tokio`.
- **TLS transport** -- out of domain; pass a TLS adapter via `with_adapter`
  or compose at the pool tier.
- **Mutation BIFs** (`application:start/1,2`, `application:stop/1`, etc.) --
  out of domain per the `erly-app-runtime` codec scope; this crate is
  read-only, mirroring the blocking sibling.
- **Sans-io codec.** Encoders, decoders, typed shapes, typed key enums,
  and the codec error type all live in `erly-app-runtime`.

### Deferred (with engineering reason)

- **Blocking runtime** -- handled by the sibling crate `erly-app-runtime-blocking`
  per ADR 0028. This crate is tokio-only.

## Definition of done for v0.1

- The seven methods (`which_applications`,
  `which_applications_with_timeout`, `loaded_applications`,
  `get_all_env`, `get_all_key`, `get_application`, `get_key`)
  work end-to-end against a real OTP node (realotp integration
  test in `tests/realotp.rs`).
- `MockAsyncAdapter`-backed unit tests cover the reply-unwrapping
  surface (`tests/reply_unwrapping.rs`) and lifecycle / driver-boundary
  surface (`tests/lifecycle.rs`).
- `From<AppRuntimeError>` flattens each codec variant into the
  matching client error variant.
- `From<DriveError<E>>` maps every async drive-error variant to
  the appropriate `AppRuntimeClientError` variant.
- All five workspace gates green.
- Scope-doc Status = `ready (v0.1)`, table row in `02-roadmap.md`
  already reflects Wave 4 "Landed" status.

## Trust model

Inherits from `erly-erldist-tokio`'s peer model: the peer has
presented a valid cookie at handshake time. Same posture as the
rest of the phase-9.5 tokio family.

## Performance budget

Per-call overhead dominated by the underlying async RPC round trip
(sub-millisecond on loopback, tens of milliseconds on a typical
LAN). Crate-local work -- envelope construction (sans-io sibling)
+ decode (sans-io sibling) + drive loop (this crate) -- is
microseconds. Benchmarks not earned (deferred-with-trigger per
ADR 0015: trigger is a workload that issues thousands of
application-runtime queries per second).

## Test strategy

- **Mock-adapter unit tests** (`tests/reply_unwrapping.rs`):
  drive each async method through `erly_otp_harness::mock_async::MockAsyncAdapter`
  with canned replies; assert reply-shape envelopes and error
  conversion paths. Pure decoder edge-cases live next to the
  codec in `erly-app-runtime::tests::decoding` (re-homed
  post-ADR-0017); this crate covers the async-driven surface.
- **Real-OTP integration test** (`tests/realotp.rs`): runs the
  seven BIF methods end-to-end against an ephemeral `erl` node
  from `erly-otp-harness::OtpFixture`. Self-skips when the OTP
  toolchain is absent. Per ADR 0016 (adapter-crate oracle carve-out),
  no separate oracle file; the codec sibling's oracle pins the wire
  shape.

## Runtime stance

The handle is movable across tasks when its adapter type satisfies
the `A: Send + 'static` bound. The mutable adapter / RPC state lives
inside the background `AsyncClient` driver task; all BIF methods take
`&self`, so concurrent shared use is an `Arc<AppRuntimeClient<_>>`
composition decision for consumers. Matches the rest of the phase-9.5
tokio family.

## Notes on design choices

- **`DriverGone` variant.** The async variant adds one error
  variant beyond the blocking sibling's surface: `DriverGone`,
  for when the background `AsyncClient` driver task exits
  unexpectedly while a call is in flight. The blocking client
  owns the poll loop inline and cannot have this failure mode.
- **`close()` returns `ShutdownResult`.** The tokio client owns a
  background driver task, so graceful shutdown has an observable
  outcome: clean task exit vs panic. The blocking sibling has no
  background task to join and therefore returns `()`.
- **`&self` methods.** Unlike the blocking sibling (`&mut self`),
  the async methods take `&self`: the driver task owns the
  mutable RPC state. The tradeoff is `Arc` wrapping for true
  concurrent callers vs `&mut self`'s exclusive-borrow
  simplicity. Same design as `erly-supervisor-tokio` and the
  rest of the phase-9.5 tokio family.
- **Error wrapping over flattening.** Same rationale as the
  blocking sibling: `AppRuntimeClientError` carries its own
  `BadRpc`, `UnexpectedReply`, and `DecodeKey` variants so
  `From<AppRuntimeError>` flattens 1:1 at the boundary. Call
  sites use `?` naturally. `Connect`, `Adapter`, `RpcTimeout`,
  `NodeDown`, `ZeroCreation`, and `DriverGone` are
  tokio-client-only variants from the `DriveError` surface. Most
  send failures in the current async driver wake pending callers as
  `NodeDown`; `Adapter` remains in the public type to preserve the
  typed source when a `DriveError::Adapter` is produced by the
  generic drive layer.
