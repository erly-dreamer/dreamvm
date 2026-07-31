# erly-file-tokio

Status: ready
Release: v0.1
Layer: 5 (depends on `erly-file`, `erly-symbols`, `erly-etf`,
`erly-rpc`, `erly-rpc-tokio`, `erly-erldist`,
`erly-erldist-tokio`)
Peer-OTP: 26.0+ (inherits from `erly-file`)

## What this crate is

The async tokio client in the `erly-file` capability triplet. It
drives the sans-io codec over `erly_rpc_tokio::AsyncClient` and
exposes the same whole-file, directory, metadata, and link operations
as `erly-file-blocking`.

## Entry points

- `FileTokioClient::connect` opens and drives a tokio distribution
  connection.
- `FileTokioClient::with_adapter` accepts a caller-supplied
  `AsyncAdapter`, `Rpc`, and `PeerInfo`.
- `rpc_timeout` and `set_rpc_timeout` control the per-call deadline.
- `peer` returns the authenticated peer identity.
- `close` shuts down the driver and returns `ShutdownResult`.

## Scope

The client mirrors `erly-file-blocking` method-for-method:

- `read_file`, `read_file_with_max`, and `list_dir`.
- `read_file_info`, `read_file_info_with_opts`, and
  `read_file_info_with_options`.
- `write_file` and `write_file_with_options`.
- `delete`, `rename`, `make_dir`, and `del_dir`.
- `change_owner`, `change_mode`, and `change_time`.
- `read_link`, `read_link_info`, `read_link_info_with_options`,
  `make_link`, and `make_symlink`.

All wire encoding and reply decoding remains in `erly-file`.
`FileTokioClientError` adds async transport failures and lifts
`FileError::BadRpc` to a family-uniform top-level variant.
`DriverGone` (the driver task died) and `SpawnNotNegotiated` (an
erpc entry point was invoked against an `Rpc` built with
`spawn_negotiated = false`) are distinct variants, not merged.

### Re-exports

Every workspace type this crate's public surface hands a caller is
nameable from the crate root, so nobody needs a second dependency to
spell something they were given (enforced by
`cargo xtask check-reexports`).

- `ConnectOptions`, `DistTokioError` (from `erly-erldist-tokio`) --
  `DistTokioError` is the `Connect` error payload; `ConnectOptions` is a
  `connect` argument.
- `Rpc` (from `erly-rpc`) -- `Rpc` is the `with_adapter` argument.
- `NodeName` (from `erly-symbols`) -- the identity type this crate's
  public signatures take and return.

## Out of scope

- Stateful `file:open/2` handles and streaming I/O.
- Native local filesystem access.
- Blocking I/O.
- Pooling, fan-out, and reconnect policy.
- Embedded TLS. A compatible async adapter supplies transport policy.

## Definition of done for v0.1

- [x] Standalone and caller-supplied adapter constructors.
- [x] Node-bound construction through
  `erly_node_tokio::Node::start_file_tokio`, returning the client, a real
  local pid, and its `AsyncMailbox`.
- [x] Method parity with `erly-file-blocking`.
- [x] Typed options for write and file-info calls.
- [x] Typed codec, timeout, node-down, adapter, driver, and
  spawn-negotiation errors.
- [x] Re-exports match the blocking sibling: the sans-io public
  surface, plus `Term` (from `erly-etf`) and `ZeroCreation` and
  `SpawnNotNegotiated` (from `erly-rpc`) for the `BadRpc { reason }`,
  `ZeroCreation`, and `SpawnNotNegotiated` error variants.
  `RpcEnvelope` is not re-exported (see the blocking scope
  doc for the rationale).
- [x] Async reply-unwrapping tests cover queries, mutations, links,
  options, peer errors, `badrpc`, and adapter failure.
- [x] Layer-map and workspace registration.
- [x] Public rustdoc includes an async usage example.

## Trust model

The remote node is one the caller chose and authenticated through
distribution. Malformed replies become typed errors. This is not a
hostile-peer security boundary.

## Performance budget

Each method sends one RPC and awaits one reply. The background driver
is shared by the client. Whole-file payload allocation is proportional
to the returned or supplied byte slice.

## Test strategy

`tests/reply_unwrapping.rs` uses `MockAsyncAdapter` to drive every
operation class through the async request/reply path. Wire-shape edge
cases and real OTP mutation behavior live in `erly-file` and
`erly-file-blocking`, respectively, because the tokio crate does not
define either contract.

## Runtime stance

Tokio. Public async methods are cancellation-state-safe. Dropping a
future leaves client state consistent, though a peer may complete an
RPC that was already sent.

## Open questions
