# erly-persistent-term-tokio

Status: anticipated (Wave 4 of the concurrency buildout)
Layer: 5 (depends on `erly-persistent-term`, `erly-symbols`, `erly-etf`,
`erly-rpc`, `erly-rpc-tokio`, `erly-erldist`, `erly-erldist-tokio`)
Peer-OTP: 21.0+ (per `persistent_term` introduction in OTP 21)

## What this crate is

The async tokio client half of ADR 0017's sans-io / -tokio pair for the OTP
`persistent_term` query surface. The async counterpart of
`erly-persistent-term-blocking`; pairs with `erly-persistent-term` (the
sans-io codec, layer 4). This crate owns the async connection-driving wrapper:

- `PersistentTermTokioClient<A: AsyncAdapter>` -- a connection-owning async
  client generic over the `erly_erldist::AsyncAdapter` trait.
- `PersistentTermTokioClient::connect(local, peer, cookie, options).await` --
  performs the EPMD lookup + dist handshake + local-caller synthesis,
  returning a ready-to-use client. Spawns an inner `AsyncClient` driver task.
- `PersistentTermTokioClient::with_adapter(adapter, rpc, peer_info)` --
  test-only constructor for `MockAsyncAdapter`-backed unit tests.
- Async method wrappers for: `get_all` (`persistent_term:get/0`), `get`
  (`get/1`, returns `Option<Term>`), `get_with_default` (`get/2`), and
  `info` (`info/0`).
- `PersistentTermTokioClientError` -- the async error type, mirroring the
  blocking sibling's variants with `DistTokioError` in place of
  `DistBlockingError` and `DriverGone` added for async driver-task failure.
  Implements `From<DriveError<A::Error>>` so `AsyncClient` can propagate
  drive-loop errors without knowing the concrete error type.

Per ADR 0017, the sans-io codec is `erly-persistent-term`. Tool builders
that want only the encoders / decoders without the I/O stack compose against
that crate directly. The blocking alternative is
`erly-persistent-term-blocking`.

Reference: `erts/preloaded/src/persistent_term.erl`.

## In scope

- `PersistentTermTokioClient<A: AsyncAdapter>` with the same BIF surface as
  the blocking sibling.
- Async connect via `erly-erldist-tokio`.
- `PersistentTermTokioClientError` with `From<DriveError<A::Error>>` and
  `From<PersistentTermError>`.
- `MockAsyncAdapter`-backed unit tests mirroring the blocking sibling's
  `reply_unwrapping.rs` test file.

## Out of scope

- **Node-bound construction** -- deferred to `erly-node-tokio` (Wave 6),
  same reason as the blocking sibling: the layer rule prevents this crate
  (layer 5) from depending on the node crate (layer 7).
- **Differential oracle** -- not applicable; this is a view crate over
  `erly-persistent-term` per ADR 0010.
- **Connection pooling** -- out of domain; compose with `erly-dist-pool-tokio`.
- **TLS transport** -- out of domain; pass a TLS adapter via `with_adapter`
  or compose at the pool tier.

## Performance budget

Cold-path "don't be embarrassing". Bottleneck is the network round trip.
