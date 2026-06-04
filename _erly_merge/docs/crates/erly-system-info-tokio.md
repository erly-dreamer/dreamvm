# erly-system-info-tokio

Status: anticipated (Wave 4 of the concurrency buildout)
Layer: 5 (depends on `erly-system-info`, `erly-symbols`, `erly-etf`,
`erly-rpc`, `erly-rpc-tokio`, `erly-erldist`, `erly-erldist-tokio`)
Peer-OTP: 26.0+ (inherits from `erly-system-info`)

## What this crate is

The async tokio client half of ADR 0017's sans-io / -tokio pair for the OTP
`erlang:system_info/1`, `erlang:statistics/1`, `erlang:memory/0,1`,
`erlang:nodes/0,1,2`, and `erlang:system_flag/2` BIF surface. The async
counterpart of `erly-system-info-blocking`; pairs with `erly-system-info`
(the sans-io codec, layer 4). This crate owns the async connection-driving
wrapper:

- `SystemInfoTokioClient<A: AsyncAdapter>` -- a connection-owning async
  client generic over the `erly_erldist::AsyncAdapter` trait.
- `SystemInfoTokioClient::connect(local, peer, cookie, options).await` --
  performs the EPMD lookup + dist handshake + local-caller synthesis,
  returning a ready-to-use client. Spawns an inner `AsyncClient` driver task.
- `SystemInfoTokioClient::with_adapter(adapter, rpc, peer_info)` -- test-only
  constructor for `MockAsyncAdapter`-backed unit tests.
- Async method wrappers for: `system_info`, `system_info_many`, `statistics`,
  `memory`, `memory_one`, `nodes`, `nodes_filtered`, `nodes_with_info`,
  `system_flag`, and `schedulers_online` convenience wrapper.
- `SystemInfoTokioClientError` -- the async error type, mirroring the blocking
  sibling's variants with `DistTokioError` in place of `DistBlockingError`
  and `DriverGone` added for async driver-task failure. Implements
  `From<DriveError<A::Error>>` so `AsyncClient` can propagate drive-loop
  errors without knowing the concrete error type.

Per ADR 0017, the sans-io codec is `erly-system-info`. Tool builders that
want only the encoders / decoders without the I/O stack compose against that
crate directly. The blocking alternative is `erly-system-info-blocking`.

Reference: `erts/preloaded/src/erlang.erl`.

## In scope

- `SystemInfoTokioClient<A: AsyncAdapter>` with the same BIF surface as the
  blocking sibling.
- Per-client RPC timeout accessors: `rpc_timeout() -> Duration`
  and `set_rpc_timeout(Duration)` (default 5 s; applies to every async method).
- Async connect via `erly-erldist-tokio`.
- `SystemInfoTokioClientError` with `From<DriveError<A::Error>>` and
  `From<SystemInfoError>`.
- `MockAsyncAdapter`-backed unit tests mirroring the blocking sibling's
  `reply_unwrapping.rs` test file.

## Out of scope

- **Node-bound construction** -- deferred to `erly-node-tokio` (Wave 6),
  same reason as the blocking sibling: the layer rule prevents this crate
  (layer 5) from depending on the node crate (layer 7).
- **Differential oracle** -- not applicable; this is a view crate over
  `erly-system-info` per ADR 0010.
- **Connection pooling** -- out of domain; compose with `erly-dist-pool-tokio`.
- **TLS transport** -- out of domain; pass a TLS adapter via `with_adapter`
  or compose at the pool tier.

## Performance budget

Cold-path "don't be embarrassing". Bottleneck is the network round trip.
