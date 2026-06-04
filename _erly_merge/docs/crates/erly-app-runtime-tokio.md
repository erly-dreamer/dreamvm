# erly-app-runtime-tokio

Status: anticipated (Wave 4 of the concurrency buildout)
Layer: 5 (depends on `erly-app-runtime`, `erly-symbols`, `erly-etf`,
`erly-rpc`, `erly-rpc-tokio`, `erly-erldist`, `erly-erldist-tokio`)
Peer-OTP: inherits from `erly-app-runtime`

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
- `AppRuntimeClient::with_adapter(adapter, rpc, peer_info)` -- test-only
  constructor for `MockAsyncAdapter`-backed unit tests.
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
- Async connect via `erly-erldist-tokio`.
- `AppRuntimeClientError` with `From<DriveError<A::Error>>` and
  `From<AppRuntimeError>`.
- `MockAsyncAdapter`-backed unit tests mirroring the blocking sibling's
  `reply_unwrapping.rs` test file.

## Out of scope

- **Node-bound construction** -- deferred to `erly-node-tokio` (Wave 6),
  same reason as the blocking sibling: the layer rule prevents this crate
  (layer 5) from depending on the node crate (layer 7).
- **Differential oracle** -- not applicable; this is a view crate over
  `erly-app-runtime` per ADR 0010.
- **Connection pooling** -- out of domain; compose with `erly-dist-pool-tokio`.
- **TLS transport** -- out of domain; pass a TLS adapter via `with_adapter`
  or compose at the pool tier.
- **Mutation BIFs** (`application:start/1,2`, `application:stop/1`, etc.) --
  out of domain per the `erly-app-runtime` codec scope; this crate is
  read-only, mirroring the blocking sibling.
