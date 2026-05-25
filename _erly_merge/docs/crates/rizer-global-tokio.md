# rizer-global-tokio

Status: anticipated (Wave 4 of the concurrency buildout)
Layer: 5 (depends on `rizer-global`, `rizer-symbols`, `rizer-etf`,
`rizer-rpc`, `rizer-rpc-tokio`, `rizer-erldist`, `rizer-erldist-tokio`)
Peer-OTP: 26.0+ (inherits from `rizer-global`)

## What this crate is

The async tokio client half of ADR 0017's sans-io / -tokio pair for the OTP
`global` module. The async counterpart of `rizer-global-blocking`; pairs with
`rizer-global` (the sans-io codec, layer 4). This crate owns the async
connection-driving wrapper:

- `GlobalClient<A: AsyncAdapter>` -- a connection-owning async client generic
  over the `rizer_erldist::AsyncAdapter` trait.
- `GlobalClient::connect(local, peer, cookie, options).await` -- performs the
  EPMD lookup + dist handshake + local-caller synthesis, returning a
  ready-to-use client. The **standalone** constructor per ADR 0022;
  fabricates a `self_pid`. Spawns an inner `AsyncClient` driver task.
- `GlobalClient::with_adapter(adapter, rpc, peer_info)` -- test-only
  constructor for `MockAsyncAdapter`-backed unit tests.
- One typed async method per BIF: `registered_names` and `whereis_name`.
  Each encodes via the sans-io sibling's encoder, drives the async RPC round
  trip via `AsyncClient::run_rpc`, and decodes the reply via the sibling's
  decoder.
- `GlobalClientError` -- the async error type, mirroring the blocking
  sibling's variants with `DistTokioError` in place of `DistBlockingError`
  and `DriverGone` added for async driver-task failure. Implements
  `From<DriveError<A::Error>>` and `From<GlobalError>`.

Per ADR 0017, the sans-io codec is `rizer-global`. The blocking alternative
is `rizer-global-blocking`.

Reference: `lib/kernel/src/global.erl`.

## In scope

- `GlobalClient<A: AsyncAdapter>` with the same BIF surface as the blocking
  sibling.
- Async connect via `rizer-erldist-tokio`.
- `GlobalClientError` with `From<DriveError<A::Error>>` and `From<GlobalError>`.
- `MockAsyncAdapter`-backed unit tests mirroring the blocking sibling's
  `reply_unwrapping.rs` test file.

## Out of scope

- **Node-bound construction** -- deferred to `rizer-node-tokio` (Wave 6),
  same reason as the blocking sibling: the layer rule prevents this crate
  (layer 5) from depending on the node crate (layer 7).
- **Differential oracle** -- not applicable; this is a view crate over
  `rizer-global` per ADR 0010.
- **Connection pooling** -- out of domain; compose with `rizer-dist-pool-tokio`.
- **TLS transport** -- out of domain; pass a TLS adapter via `with_adapter`
  or compose at the pool tier.
- **Mutation BIFs** (`global:register_name/2`, `global:unregister_name/1`,
  `global:re_register_name/2`, `global:send/2`) -- out of domain per the
  `rizer-global` codec scope; this crate is read-only, mirroring the blocking
  sibling.
