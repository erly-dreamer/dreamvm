# rizer-net-kernel-tokio

Status: anticipated (Wave 4 of the concurrency buildout)
Layer: 5 (depends on `rizer-net-kernel`, `rizer-symbols`, `rizer-etf`,
`rizer-rpc`, `rizer-rpc-tokio`, `rizer-erldist`, `rizer-erldist-tokio`)
Peer-OTP: 25.0+ for `get_state`; 26.0+ for `allowed` (inherits from `rizer-net-kernel`)

## What this crate is

The async tokio client half of ADR 0017's sans-io / -tokio pair for the OTP
`net_kernel` module. The async counterpart of `rizer-net-kernel-blocking`;
pairs with `rizer-net-kernel` (the sans-io codec, layer 4). This crate owns
the async connection-driving wrapper:

- `NetKernelClient<A: AsyncAdapter>` -- a connection-owning async client
  generic over the `rizer_erldist::AsyncAdapter` trait.
- `NetKernelClient::connect(local, peer, cookie, options).await` -- performs
  the EPMD lookup + dist handshake + local-caller synthesis, returning a
  ready-to-use client. The **standalone** constructor per ADR 0022; fabricates
  a `self_pid`. Spawns an inner `AsyncClient` driver task.
- `NetKernelClient::with_adapter(adapter, rpc, peer_info)` -- test-only
  constructor for `MockAsyncAdapter`-backed unit tests.
- One typed async method per BIF: `nodename`, `get_state`, `get_net_ticktime`,
  and `allowed`. Each encodes via the sans-io sibling's encoder, drives the
  async RPC round trip via `AsyncClient::run_rpc`, and decodes the reply via
  the sibling's decoder.
- `NetKernelClientError` -- the async error type, mirroring the blocking
  sibling's variants with `DistTokioError` in place of `DistBlockingError`
  and `DriverGone` added for async driver-task failure. Implements
  `From<DriveError<A::Error>>` and `From<NetKernelError>`.

Per ADR 0017, the sans-io codec is `rizer-net-kernel`. The blocking
alternative is `rizer-net-kernel-blocking`.

Reference: `lib/kernel/src/net_kernel.erl`.

## In scope

- `NetKernelClient<A: AsyncAdapter>` with the same BIF surface as the
  blocking sibling (`nodename`, `get_state`, `get_net_ticktime`, `allowed`).
- Async connect via `rizer-erldist-tokio`.
- `NetKernelClientError` with `From<DriveError<A::Error>>` and
  `From<NetKernelError>`.
- `MockAsyncAdapter`-backed unit tests mirroring the blocking sibling's
  `reply_unwrapping.rs` test file.

## Out of scope

- **Node-bound construction** -- deferred to `rizer-node-tokio` (Wave 6),
  same reason as the blocking sibling: the layer rule prevents this crate
  (layer 5) from depending on the node crate (layer 7).
- **Differential oracle** -- not applicable; this is a view crate over
  `rizer-net-kernel` per ADR 0010.
- **Connection pooling** -- out of domain; compose with `rizer-dist-pool-tokio`.
- **TLS transport** -- out of domain; pass a TLS adapter via `with_adapter`
  or compose at the pool tier.
- **Mutation BIFs** (`net_kernel:connect_node/1`, `net_kernel:disconnect_node/1`,
  `net_kernel:allow/1`, `net_kernel:set_net_ticktime/1`) -- out of domain per
  the `rizer-net-kernel` codec scope; this crate is read-only, mirroring the
  blocking sibling.
