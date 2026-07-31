# erly-port-info-tokio

Status: ready
Release: v0.1
Layer: 5 (depends on `erly-port-info`, `erly-symbols`, `erly-etf`,
`erly-rpc`, `erly-rpc-tokio`, `erly-erldist`,
`erly-erldist-tokio`)
Peer-OTP: 26.0+ (inherits from `erly-port-info`)

## What this crate is

The Tokio client in the `erly-port-info` capability triplet. It calls
OTP's `erlang:ports/0` and `erlang:port_info/1,2` over an asynchronous
distribution adapter and returns the codec's typed port metadata.

The sans-io sibling `erly-port-info` owns request and reply semantics.
`erly-port-info-blocking` provides the same operations for synchronous
tools. This crate adds only the Tokio connection lifecycle and async
drive loop.

The intended callers are Tokio services and operator tools that
enumerate BEAM ports, correlate spawned OS processes, or inspect port
queues without blocking a runtime worker.

Reference: `erts/preloaded/src/erlang.erl:12248-12322` and
`erts/doc/src/erlang_port_info.md` in the pinned OTP tree.

## Scope

`PortInfoTokioClient<A: AsyncAdapter + Send + 'static>` is a
trigger-and-collect client. It exposes:

- `connect` for a standalone plaintext distribution connection.
- `with_adapter` for authenticated caller-owned adapters and tests.
- `ports` for `erlang:ports/0`.
- `info` for `erlang:port_info/1`.
- `info_item` for every typed `erlang:port_info/2` item.
- `rpc_timeout`, `set_rpc_timeout`, `peer`, and async `close`.

`info` returns `PortInfoTokioClientError::PortDead` when OTP returns
`undefined`. `info_item` returns `Ok(None)` for the same dead-port
signal. For `registered_name`, a live unregistered port remains
`Some(PortInfoItem::RegisteredName(None))`, matching OTP's bare `[]`
reply.

The error surface mirrors the blocking sibling and adds Tokio driver
failures:

- `Connect`, `Adapter`, `RpcTimeout`, `NodeDown`, `DriverGone`,
  `SpawnNotNegotiated`, and `ZeroCreation` for transport and lifecycle
  failures. `DriverGone` means the driver task died; `SpawnNotNegotiated`
  means an erpc entry point was invoked against an `Rpc` built with
  `spawn_negotiated = false` -- distinct faults, not merged.
- `PortDead` for `port_info/1`'s `undefined` reply.
- Top-level `BadRpc` for uniform retry matching across capabilities.
- `Codec` for all other `PortInfoError` variants.

All public async query methods are cancellation-state-safe. Dropping a
pending call future cancels its waiter without corrupting the shared
driver. A request already sent to the peer may still complete there.

Port queries are read-only, so graceful close has no peer-side cleanup
RPC.

## Entry points

`PortInfoTokioClient::connect` opens and owns a Tokio distribution
connection. `PortInfoTokioClient::with_adapter` accepts an existing
`AsyncAdapter`, `Rpc`, and `PeerInfo` triple for custom transports or
tests.

Node-bound construction belongs on `erly-node-tokio` because this
layer-5 crate cannot depend upward on the layer-7 node crate. That
entry point is shipped as `Node::start_port_info_tokio`.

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
- `NodeName`, `Port` (from `erly-symbols`) -- the identity types this
  crate's public signatures take and return.

## Out of scope

- Sans-io encoding and decoding, which live in `erly-port-info`.
- Blocking calls, which live in `erly-port-info-blocking`.
- Port control, commands, closing, and ownership transfer. This family
  is read-only inspection.
- Connection pooling and multi-node fan-out.
- Embedded TLS. Pass a Tokio TLS adapter to `with_adapter`.
- Cookie-file discovery, reconnection, and backoff.
- Logging and Salsa.

## Definition of done for v0.1

- [x] All codec operations are exposed as typed async methods.
- [x] Dead-port and unregistered-name distinctions match OTP.
- [x] Codec `BadRpc` is lifted to the client-level variant.
- [x] Driver, timeout, connection, spawn-negotiation, and identity
  failures are typed.
- [x] Mock tests cover all methods, every item option, errors, ordered
  reuse, decode recovery, cancellation, and shutdown.
- [x] A live test exercises the client against the pinned OTP.
- [x] Zero creation fails before network I/O.
- [x] Public rustdoc describes construction, results, and runtime
  behavior.

## Trust model

The selected peer is cookie-authenticated by the distribution layer.
Malformed replies become typed codec errors; this crate does not panic
or invent metadata. It is not a hostile-peer sandbox.

## Performance budget

The network round trip dominates each operation. The adapter adds one
driver command and one reply wakeup per query. Benchmarks are deferred
until a multi-node polling workload shows this wrapper is a bottleneck.

## Test strategy

Mock-adapter tests drive `ports`, `info`, and all `info_item` options
through the full async RPC path. Lifecycle tests cover ordered reuse,
recovery after a decode error, cancellation of a pending request, and
clean shutdown. The live integration test queries stable system ports
on the mise-pinned OTP. The codec's committed oracle remains the wire
authority; this adapter adds no separate oracle per ADR 0016.
