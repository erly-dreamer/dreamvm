# erly-app-runtime-tokio

Status: ready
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
- One typed async method per query BIF: `which_applications`,
  `which_applications_with_timeout`, `loaded_applications`, `get_all_env`,
  `get_all_key`, `get_application`, and `get_key`. Plus seventeen async
  lifecycle-mutation methods: `load`, `unload`, `start`, `start_with_type`,
  `stop`, `ensure_started`, `ensure_started_with_type`,
  `ensure_all_started`, `ensure_all_started_with_type`,
  `ensure_all_started_with_mode`, `permit`, `set_env`, `set_env_with_opts`,
  `set_env_kv`, `set_env_kv_with_opts`, `unset_env`, `unset_env_with_opts`
  -- twenty-four methods total. Each encodes via the sans-io sibling's
  encoder, drives the async RPC round trip via `AsyncClient::run_rpc`, and
  decodes the reply via the sibling's decoder.
- `AppRuntimeClientError` -- the async error type, mirroring the blocking
  sibling's variants (including the mutation-only `MutationFailed` and
  `EnsureAllStartedFailed`) with `DistTokioError` in place of
  `DistBlockingError`, `SpawnNotNegotiated` added for an erpc call made
  without a negotiated spawn flag, and `DriverGone` added for async
  driver-task failure. Implements `From<DriveError<A::Error>>` and
  `From<AppRuntimeError>`.

Per ADR 0017, the sans-io codec is `erly-app-runtime`. The blocking
alternative is `erly-app-runtime-blocking`.

Reference: `lib/kernel/src/application.erl`.

## In scope

- `AppRuntimeClient<A: AsyncAdapter>` with the same BIF surface as the
  blocking sibling: the seven query methods (`which_applications`,
  `which_applications_with_timeout`, `loaded_applications`, `get_all_env`,
  `get_all_key`, `get_application`, `get_key`) plus the seventeen
  lifecycle-mutation methods (`load`, `unload`, `start`,
  `start_with_type`, `stop`, `ensure_started`, `ensure_started_with_type`,
  `ensure_all_started`, `ensure_all_started_with_type`,
  `ensure_all_started_with_mode`, `permit`, `set_env`,
  `set_env_with_opts`, `set_env_kv`, `set_env_kv_with_opts`,
  `unset_env`, `unset_env_with_opts`).
- Per-client RPC timeout accessors: `rpc_timeout() -> Duration`
  and `set_rpc_timeout(Duration)` (default 5 s; applies to every async method).
- `peer(&self) -> &PeerInfo` and `close(self).await -> ShutdownResult`.
- Async connect via `erly-erldist-tokio`.
- `AppRuntimeClientError` with `From<DriveError<A::Error>>` and
  `From<AppRuntimeError>`, including the mutation-only `MutationFailed`
  and `EnsureAllStartedFailed` variants.
- `MockAsyncAdapter`-backed unit tests mirroring the blocking sibling's
  `reply_unwrapping.rs` test file, covering both query and mutation BIFs.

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
- `Atom`, `NodeName` (from `erly-symbols`) -- the identity types this
  crate's public signatures take and return.

## Out of scope

### Deferred (mirrors the codec)

BIF coverage mirrors `erly-app-runtime`; the codec doc is the
authority for the full list, including the deferred `load/2`
(distributed-nodes form), `load/1`'s raw `AppSpec` tuple form, and
`takeover/2`. See `docs/crates/erly-app-runtime.md` *Deferred*.

### Out of domain

- **Node-bound construction** -- lives on the node host
  (`erly-node-tokio`) per ADR 0025, same reason as the blocking
  sibling: the layer rule prevents this crate (layer 5) from
  depending on the node crate (layer 7). The shipped tokio entry point is
  `erly_node_tokio::Node::start_app_runtime_tokio`.
- **Differential oracle** -- not applicable; this is an adapter-crate
  per ADR 0016 (adapter-crate oracle carve-out); the wire-format oracle
  is owned by `erly-app-runtime`.
- **Connection pooling** -- out of domain; compose with `erly-dist-pool-tokio`.
- **TLS transport** -- out of domain; pass a TLS adapter via `with_adapter`
  or compose at the pool tier.
- **Blocking runtime** -- per ADR 0017 / ADR 0029 capability triplet
  shape, the blocking surface lives in the sibling crate
  `erly-app-runtime-blocking` (shipped). This crate is tokio-only by
  design; the two siblings are separate crates with separate runtime
  dependencies, not feature flags on one crate.
- **Sans-io codec.** Encoders, decoders, typed shapes, typed key enums,
  and the codec error type all live in `erly-app-runtime`.

## Definition of done for v0.1

- The seven query methods (`which_applications`,
  `which_applications_with_timeout`, `loaded_applications`,
  `get_all_env`, `get_all_key`, `get_application`, `get_key`)
  work end-to-end against a real OTP node (realotp integration
  test in `tests/realotp.rs`).
- The seventeen mutation methods flow reply envelopes through the
  async drive loop correctly (mock-adapter coverage in
  `tests/reply_unwrapping.rs`); ok-branch and error-branch
  (`MutationFailed`, `EnsureAllStartedFailed`) both exercised.
- `MockAsyncAdapter`-backed unit tests cover the reply-unwrapping
  surface (`tests/reply_unwrapping.rs`) and lifecycle / driver-boundary
  surface (`tests/lifecycle.rs`).
- `From<AppRuntimeError>` flattens each codec variant (including
  `MutationFailed` and `EnsureAllStartedFailed`) into the matching
  client error variant.
- `From<DriveError<E>>` maps every async drive-error variant to
  the appropriate `AppRuntimeClientError` variant.
- All five workspace gates green.
- Scope-doc Status = `ready (v0.1)`, table row in `02-roadmap.md`
  reflects the landed status.

## Trust model

Inherits from `erly-erldist-tokio`'s peer model: the peer has
presented a valid cookie at handshake time. Same posture as the
rest of the live-node tokio family.

## Performance budget

Per-call overhead dominated by the underlying async RPC round trip
(sub-millisecond on loopback, tens of milliseconds on a typical
LAN). Crate-local work -- envelope construction (sans-io sibling)
+ decode (sans-io sibling) + drive loop (this crate) -- is
microseconds. Benchmarks not earned (deferred-with-trigger per
ADR 0015: trigger is a workload that issues thousands of
application-runtime queries per second).

## Test strategy

- **Mock-adapter unit tests** (`tests/reply_unwrapping.rs`, 32 tests):
  drive each async method (query and mutation) through
  `erly_otp_harness::mock_async::MockAsyncAdapter` with canned
  replies; assert reply-shape envelopes (`undefined` / `{ok, _}`
  for queries; ok / `MutationFailed` / `EnsureAllStartedFailed`
  for mutations) and error conversion paths. Pure decoder
  edge-cases live next to the codec in
  `erly-app-runtime::tests::decoding` (re-homed post-ADR-0017);
  this crate covers the async-driven surface.
- **Real-OTP integration test** (`tests/realotp.rs`): runs the
  seven query BIF methods end-to-end against an ephemeral `erl`
  node from `erly-otp-harness::OtpFixture`. Self-skips when the
  OTP toolchain is absent. Per ADR 0016 (adapter-crate oracle
  carve-out), no separate oracle file; the codec sibling's oracle
  pins the wire shape.

## Runtime stance

The handle is movable across tasks when its adapter type satisfies
the `A: Send + 'static` bound. The mutable adapter / RPC state lives
inside the background `AsyncClient` driver task; all BIF methods take
`&self`, so concurrent shared use is an `Arc<AppRuntimeClient<_>>`
composition decision for callers. Matches the rest of the live-node
tokio family.

## Notes on design choices

- **`DriverGone` variant.** The async variant adds one error
  variant beyond the blocking sibling's surface: `DriverGone`,
  for when the background `AsyncClient` driver task exits
  unexpectedly while a call is in flight. The blocking client
  owns the poll loop inline and cannot have this failure mode.
- **`SpawnNotNegotiated` variant.** Surfaced from `DriveError`
  when an erpc entry point is invoked against an `Rpc` built
  with `spawn_negotiated = false`; erpc requires `DFLAG_SPAWN`
  to have been negotiated at the dist handshake. Distinct from
  `DriverGone`: the driver task is alive, the caller's `Rpc`
  configuration is the fault. Construct the `Rpc` via
  `Rpc::new(local, true)` only when the adapter's
  `negotiated_flags()` contains `DFlag::Spawn`.
- **`close()` returns `ShutdownResult`.** The tokio client owns a
  background driver task, so graceful shutdown has an observable
  outcome: clean task exit vs panic. The blocking sibling has no
  background task to join and therefore returns `()`.
- **`&self` methods.** Unlike the blocking sibling (`&mut self`),
  the async methods take `&self`: the driver task owns the
  mutable RPC state. The tradeoff is `Arc` wrapping for true
  concurrent callers vs `&mut self`'s exclusive-borrow
  simplicity. Same design as `erly-supervisor-tokio` and the
  rest of the live-node tokio family.
- **Error wrapping over flattening.** Same rationale as the
  blocking sibling: `AppRuntimeClientError` carries its own
  `BadRpc`, `UnexpectedReply`, and `DecodeKey` variants so
  `From<AppRuntimeError>` flattens 1:1 at the boundary. Call
  sites use `?` naturally. `Connect`, `Adapter`, `RpcTimeout`,
  `NodeDown`, `ZeroCreation`, `SpawnNotNegotiated`, and `DriverGone` are
  tokio-client-only variants from the `DriveError` surface. Most
  send failures in the current async driver wake pending callers as
  `NodeDown`; `Adapter` remains in the public type to preserve the
  typed source when a `DriveError::Adapter` is produced by the
  generic drive layer.
