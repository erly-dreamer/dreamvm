# erly-net-kernel-tokio

Status: ready
Release: v0.1
Layer: 5 (depends on `erly-net-kernel`, `erly-symbols`, `erly-etf`,
`erly-rpc`, `erly-rpc-tokio`, `erly-erldist`, `erly-erldist-tokio`)
Peer-OTP: 25.0+ for `get_state`; 26.0+ for `allowed` (inherits from `erly-net-kernel`)

## What this crate is

The async tokio client half of ADR 0017's sans-io / -tokio pair for the OTP
`net_kernel` module. The async counterpart of `erly-net-kernel-blocking`;
pairs with `erly-net-kernel` (the sans-io codec, layer 4). This crate owns
the async connection-driving wrapper:

- `NetKernelClient<A: AsyncAdapter>` -- a connection-owning async client
  generic over the `erly_erldist::AsyncAdapter` trait.
- `NetKernelClient::connect(local, peer, cookie, options).await` -- performs
  the EPMD lookup + dist handshake + local-caller synthesis, returning a
  ready-to-use client. The **standalone** constructor per ADR 0022; fabricates
  a `self_pid`, and carries the handshake's negotiated `DFLAG_SPAWN`
  capability into the RPC state machine. Spawns an inner `AsyncClient` driver
  task.
- `NetKernelClient::with_adapter(adapter, rpc, peer_info)` -- ADR-0024
  constructor for sharing an adapter across BIF families or wiring a
  non-default transport (TLS, bespoke); also backs `MockAsyncAdapter`
  unit tests.
- One typed async method per BIF: five queries (`nodename`, `get_state`,
  `get_net_ticktime`, `allowed`, `dflag_unicode_io`) and three mutations
  (`set_net_ticktime`, `allow`, `setopts`). Each encodes via the sans-io
  sibling's encoder, drives the async RPC round trip via
  `AsyncClient::run_rpc`, and decodes the reply via the sibling's decoder.
  `setopts` takes a typed `&[InetOpt]` (from `erly-inet-opts`, re-exported
  through the codec) plus the target node atom (or `new`).
  `dflag_unicode_io` takes a `Pid` argument (from `erly-symbols`,
  re-exported through the codec) selecting which pid's connection to
  inspect.
- `NetKernelClientError` -- the async error type, mirroring the blocking
  sibling's variants with `DistTokioError` in place of `DistBlockingError`
  and `SpawnNotNegotiated` / `DriverGone` added for, respectively, an erpc
  entry point invoked before `DFLAG_SPAWN` negotiation and async
  driver-task failure. Implements `From<DriveError<A::Error>>` and
  `From<NetKernelError>`.

Per ADR 0017, the sans-io codec is `erly-net-kernel`. The blocking
alternative is `erly-net-kernel-blocking`.

Reference: `lib/kernel/src/net_kernel.erl`.

## In scope

- `NetKernelClient<A: AsyncAdapter>` with the same BIF surface as the
  blocking sibling (`nodename`, `get_state`, `get_net_ticktime`,
  `allowed`, `dflag_unicode_io`, `set_net_ticktime`, `allow`, `setopts`).
- Per-client RPC timeout accessors: `rpc_timeout() -> Duration`
  and `set_rpc_timeout(Duration)` (default 5 s; applies to every async method).
- Async connect via `erly-erldist-tokio`.
- `NetKernelClientError` with `From<DriveError<A::Error>>` and
  `From<NetKernelError>`.
- `MockAsyncAdapter`-backed unit tests mirroring the blocking sibling's
  `reply_unwrapping.rs` test file.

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
- The codec's `NodeName` (the `net_kernel:nodename/0` reply enum) is
  re-exported as `NetKernelNodeName`, matching the alias `client.rs` already
  uses internally, so the root's plain `NodeName` is the dist identity type
  every sibling client crate means by it.

## Out of scope

### Out of domain

- **Node-bound construction** lives on the host crate as
  `Node::start_net_kernel_tokio` on `erly-node-tokio` (ADR 0025). The
  layer rule prevents this crate (layer 5) from depending on the
  node crate (layer 7). The Node method is shipped for callers that
  need a real local pid and a shared peer connection.
- **Differential oracle** -- not applicable; this is an adapter-crate
  per ADR 0016 (adapter-crate oracle carve-out); the wire-format oracle
  lives in `erly-net-kernel` and `erly-etf`.
- **Connection pooling** -- out of domain; compose with `erly-dist-pool-tokio`.
- **TLS transport** -- out of domain; pass a TLS adapter via `with_adapter`
  or compose at the pool tier.
- **Blocking runtime** -- handled by the sibling crate
  `erly-net-kernel-blocking` per ADR 0028. This crate is async-only.

### Deferred (with engineering reason)

- **Mutation BIFs the codec defers.** `connect_node/1`, `disconnect/1`,
  `start/1,2`, `stop/0` are deferred in the codec
  (`erly-net-kernel`) with concrete engineering blockers (needs-second-
  node topology for `connect_node`/`disconnect`, self-defeating-over-dist
  / trivial-error-only oracle for `start`/`stop`). See that crate's
  Deferred section for the full reasoning. This wrapper inherits the
  deferral; a corresponding async method lands here when the codec
  ships the BIF.
- **`setopts` real-OTP coverage.** The `setopts` async method is
  **shipped** (encode + decode + `MockAsyncAdapter` reply-unwrapping
  tests), but its realotp / oracle coverage is deferred on the
  2-node-dist blocker: a faithful probe needs a second connected peer.
  Same blocker class as `connect_node` / `disconnect`. See the codec's
  Test strategy for detail.
- **`nodes_info/0` async method.** Inherits the codec's deferral:
  the codec cannot decode the opaque `#net_address{}` record without
  committed fixtures from a peer whose address shape has been
  observed (see `erly-net-kernel`'s Deferred section). A
  corresponding async method lands here when the codec ships
  `nodes_info`.

## Definition of done for v0.1

- Every async method (`nodename`, `get_state`, `get_net_ticktime`,
  `allowed`, `dflag_unicode_io`, `set_net_ticktime`, `allow`, `setopts`)
  round-trips end-to-end via `MockAsyncAdapter`.
- Reply-unwrapping tests cover the happy and malformed paths for each BIF
  (in `tests/reply_unwrapping.rs`), including `setopts` (`Ok` /
  `Error(noconnection)` / `Ignored` / `UnexpectedReply`) and
  `dflag_unicode_io` (`true` / `false` / `UnexpectedReply`).
- Live-only error variants are exercised: adapter send error surfaces as
  `NodeDown` (async tier drains wakers before returning), `BadRpc` envelope
  is caught and mapped, `DriverGone` variant exists and displays correctly,
  `SpawnNotNegotiated` surfaces distinctly from `DriverGone` when an erpc
  entry point (`erpc_call` / `erpc_cast`) is invoked on an `Rpc` built with
  `spawn_negotiated = false`.
- `From<DriveError<A::Error>>` maps each `DriveError` variant onto the
  corresponding `NetKernelClientError` variant.
- `From<NetKernelError>` flattens each codec variant into the matching
  live variant so `?` propagation works naturally.
- Real-OTP coverage is via the blocking sibling's `tests/realotp.rs` per
  ADR 0016 (adapter-crate oracle carve-out): this crate is a thin async
  driver layer over the same codec and the same wire format; codec
  correctness is covered by the codec tests + the blocking sibling's
  integration test.
- All five workspace gates green.
- Scope-doc Status = `ready (v0.1)`, row added to
  `docs/design/02-roadmap.md`.

## Trust model

Inherits from `erly-erldist-tokio`'s peer model: the peer has presented
a valid cookie at handshake time. Same posture as the rest of the
live-node live family.

## Performance budget

Per-call overhead dominated by the underlying async RPC round trip
(sub-millisecond on loopback, tens of milliseconds on a typical LAN).
Crate-local work -- envelope construction (sans-io sibling) + decode
(sans-io sibling) + tokio oneshot + drive loop (this crate) -- is
microseconds. Benchmarks not earned (deferred-with-trigger per ADR 0015).

## Test strategy

- **`MockAsyncAdapter` unit tests** (`tests/reply_unwrapping.rs`): drive
  each async method through `erly_otp_harness::mock_async::MockAsyncAdapter`
  with canned replies. Pure decoder edge cases live in
  `erly-net-kernel::tests::decoding`; this crate covers the
  async-drive-loop surface:
  - Happy-path "reply through async drive loop" sanity tests per BIF,
    including `set_net_ticktime`'s three success outcomes
    (Unchanged/ChangeInitiated/OngoingChangeTo), `allow`'s three
    outcomes (Allowed/Rejected/Ignored), `dflag_unicode_io`'s two
    outcomes (true/false), and `setopts`'s
    Ok/Error/Ignored outcomes.
  - Malformed reply paths (non-atom nodename, non-map get_state, bad
    get_net_ticktime tuple, bad allowed reply, bad dflag_unicode_io
    reply, bad set_net_ticktime reply, bad allow reply, bad setopts
    reply).
  - Live-only failure variants: adapter send error (`build_failing_live`
    surfaces as `NodeDown` via waker drain), `BadRpc` envelope mapping,
    display assertions.
- **Real-OTP coverage** inherited from `erly-net-kernel-blocking`'s
  `tests/realotp.rs` per ADR 0016. The codec and wire format are shared;
  the async transport is validated by the `erly-erldist-tokio` family's
  own tests.

## Runtime stance

`NetKernelClient<A>` is `Send` when `A: Send + 'static` (the generic
bound on `connect`). All BIF methods take `&self` (not `&mut self`) --
the async driver task owns the mutable adapter state internally, so
callers may hold a shared reference and drive multiple concurrent
queries. Matches the async-client family pattern.
