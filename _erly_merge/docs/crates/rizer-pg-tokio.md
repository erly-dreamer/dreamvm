# rizer-pg-tokio

Status: anticipated (Wave 4 of the concurrency buildout)
Layer: 5 (depends on `rizer-pg`, `rizer-symbols`, `rizer-etf`,
`rizer-rpc`, `rizer-rpc-tokio`, `rizer-erldist`, `rizer-erldist-tokio`)
Peer-OTP: 26.0+ (inherits from `rizer-pg`)

## What this crate is

The async tokio client half of ADR 0017's sans-io / -tokio pair for the OTP
`pg` module. The async counterpart of `rizer-pg-blocking`; pairs with
`rizer-pg` (the sans-io codec, layer 4). This crate owns the async
connection-driving wrapper:

- `PgClient<A: AsyncAdapter>` -- a connection-owning async client generic
  over the `rizer_erldist::AsyncAdapter` trait.
- `PgClient::connect(local, peer, cookie, options).await` -- performs the
  EPMD lookup + dist handshake + local-caller synthesis, returning a
  ready-to-use client. The **standalone** constructor per ADR 0022;
  fabricates a `self_pid`. Spawns an inner `AsyncClient` driver task.
- `PgClient::with_adapter(adapter, rpc, peer_info)` -- test-only constructor
  for `MockAsyncAdapter`-backed unit tests.
- One typed async method per BIF: `which_groups`, `get_members`, and
  `get_local_members`. Each encodes via the sans-io sibling's encoder,
  drives the async RPC round trip via `AsyncClient::run_rpc`, and decodes
  the reply via the sibling's decoder.
- `PgClientError` -- the async error type, mirroring the blocking sibling's
  variants with `DistTokioError` in place of `DistBlockingError` and
  `DriverGone` added for async driver-task failure. Implements
  `From<DriveError<A::Error>>` and `From<PgError>`.

Note: the `which_groups` vs `get_members`/`get_local_members` unknown-scope
asymmetry is in OTP (`pg.erl`), not in this client. Unknown scope to
`which_groups` surfaces as `BadRpc`; the other two return `[]`.

Per ADR 0017, the sans-io codec is `rizer-pg`. The blocking alternative is
`rizer-pg-blocking`.

Reference: `lib/kernel/src/pg.erl`.

## In scope

- `PgClient<A: AsyncAdapter>` with the same BIF surface as the blocking sibling.
- Async connect via `rizer-erldist-tokio`.
- `PgClientError` with `From<DriveError<A::Error>>` and `From<PgError>`.
- `MockAsyncAdapter`-backed unit tests mirroring the blocking sibling's
  `reply_unwrapping.rs` test file.

## Out of scope

- **Node-bound construction** -- deferred to `rizer-node-tokio` (Wave 6),
  same reason as the blocking sibling: the layer rule prevents this crate
  (layer 5) from depending on the node crate (layer 7).
- **Differential oracle** -- not applicable; this is a view crate over
  `rizer-pg` per ADR 0010.
- **Connection pooling** -- out of domain; compose with `rizer-dist-pool-tokio`.
- **TLS transport** -- out of domain; pass a TLS adapter via `with_adapter`
  or compose at the pool tier.
