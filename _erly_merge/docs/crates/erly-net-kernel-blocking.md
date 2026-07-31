# erly-net-kernel-blocking

Status: ready
Release: v0.1
Layer: 5 (depends on `erly-net-kernel`, `erly-symbols`, `erly-etf`,
`erly-rpc`, `erly-erldist`, `erly-erldist-blocking`)
Peer-OTP: 26.0+ (inherits from `erly-net-kernel`)

## What this crate is

The blocking client half of ADR 0017's sans-io / -blocking pair for the OTP
`net_kernel` module. Pairs with `erly-net-kernel` (the sans-io codec,
layer 4); this crate owns the connection-driving wrapper:

- `NetKernelClient<A: Adapter>` -- a connection-owning client generic over
  the `erly-erldist::Adapter` trait (re-exported via
  `erly-erldist-blocking`).
- `NetKernelClient::connect(local, peer, cookie, options)` -- performs
  the EPMD lookup + dist handshake + local-caller synthesis, returning a
  ready-to-use client. The **standalone** constructor per ADR 0022;
  fabricates a `self_pid`.
- `NetKernelClient::with_adapter(adapter, rpc, peer_info)` --
  ADR-0024 constructor for sharing an existing adapter across
  multiple BIF families or wiring a non-default transport (TLS,
  bespoke). Bypasses `connect` when the caller already holds
  an authenticated adapter + Rpc; useful for multi-family
  wrappers that chain several client constructors on a single
  connection. Also the entry point tests use to drive the
  lifecycle through a recording `MockAdapter`.
- **Node-bound construction** lives on the host crate as
  [`Node::start_net_kernel_blocking`](erly-node-blocking.md), per ADR 0025.
  The Node-bound entry point cannot live on `NetKernelClient`
  itself without violating the layer rule (`erly-node-blocking` is layer 7,
  this crate is layer 5); `Node::start_net_kernel_blocking` borrows a
  real local pid from the Node's `ProcessRegistry`, wires this
  client to the Node-owned adapter, and returns
  `(NetKernelClient, Pid)` so the caller can `recv` on the
  mailbox. See *Identity sources* below.
- One typed method per BIF: five queries (`nodename`, `get_state`,
  `get_net_ticktime`, `allowed`, `dflag_unicode_io`) and three mutations
  (`set_net_ticktime`, `allow`, `setopts`) -- each of which encodes its
  arguments via the sans-io sibling's encoder, drives the RPC round
  trip, and decodes the reply via the sibling's decoder. `setopts`
  takes a typed `&[InetOpt]` (from `erly-inet-opts`, re-exported
  through the codec) plus the target node atom (or `new`).
  `dflag_unicode_io` takes a `Pid` argument (from `erly-symbols`,
  re-exported through the codec) selecting which pid's connection to
  inspect.
- `NetKernelClientError` -- the blocking error type, with nine variants
  covering both codec-side failures (re-surfaced via
  `From<NetKernelError>`) and blocking-only failures (`Connect`, `Adapter`,
  `RpcTimeout`, `NodeDown`, `ZeroCreation`). Includes `BadRpc` lifted
  from the codec so remote crash envelopes are visible at the top level.

Per ADR 0017, the sans-io codec is `erly-net-kernel`. Tool builders
that want only the encoders / decoders without the I/O stack compose
against that crate directly.

This crate is the blocking client half of the `erly-net-kernel` capability
triplet (ADR 0029). The sans-io codec is `erly-net-kernel`; the tokio sibling
is `erly-net-kernel-tokio` (shipped, Status: ready). All three share the
same wire shape and method names.

See `docs/stewardship/capability-family-shape.md` for the cross-crate shape
conventions (entry points, BadRpc lifting, group-leader handling, test strategy).

Reference: `lib/kernel/src/net_kernel.erl`.

## Identity sources

Per ADR 0022, every client-style crate that synthesises caller
identity exposes two constructors -- one for the **standalone**
shape (no `erly-node-blocking` present; identity is fabricated) and one
for the **Node-bound** shape (a hosting `erly-node-blocking`'s
`ProcessRegistry` is the source of truth for the local pid).

- **Standalone** (`NetKernelClient::connect`). The constructor
  above synthesises a fabricated `self_pid` against the
  supplied `LocalCaller`. The pid is never registered with any
  peer, serves only as the originator-slot value the wire
  format demands, and inherits the `block_call` Gleader
  divergence (see `docs/by-design.md`). Mode-A initiator-only
  callers with no `erly-node-blocking` use this path. The
  `with_adapter` constructor on this same type covers the
  pre-authenticated-adapter case (ADR 0024); the Node-bound
  counterpart below covers the hosted-Node case.

- **Node-bound** (`Node::start_net_kernel_blocking`, **shipped**;
  hosted on `erly-node-blocking` per ADR 0025).
  When a caller is running a `erly_node_blocking::Node`, the
  Node-bound constructor borrows a real local pid from the
  Node's `ProcessRegistry`, binds this client to it, and
  returns the pid to the caller so they can `recv` on the
  mailbox. Reply routing lands in a real mailbox;
  `group_leader: self_pid` becomes meaningful (IO arrives as
  messages, not silent drops); peer-side
  `process_info(Pid, ...)` sees a real live pid.

The two constructors share the rest of the public surface; the
typed BIF methods and the error type are identical on either
path. State-machine logic does not branch on which constructor
was used.

## Scope

This crate adds nothing to the BIF family that `erly-net-kernel` does
not already cover -- it is the I/O adapter for the codec, no more. The
full BIF coverage, behavioural guarantees, type rationale, performance
budget, test strategy, and design notes live in
`docs/crates/erly-net-kernel.md`. The shared content is deliberately
not duplicated here: the codec doc is the authority.

What this crate adds on top of the codec:

- The `NetKernelClient` type and its `connect` constructor.
- Per-client RPC timeout accessors: `rpc_timeout() -> Duration`
  and `set_rpc_timeout(Duration)` (default 5 s; applies to every
  blocking method).
- The seven blocking methods that drive each BIF round trip through an
  `Adapter`.
- The five blocking-only `NetKernelClientError` variants (`Connect`,
  `Adapter`, `RpcTimeout`, `NodeDown`, `ZeroCreation`) plus `BadRpc`
  lifted from the codec for top-level visibility.
- `From<NetKernelError>` so codec errors flatten naturally into the
  blocking error during `?` propagation.

### Re-exports

Every workspace type this crate's public surface hands a caller is
nameable from the crate root, so nobody needs a second dependency to
spell something they were given (enforced by
`cargo xtask check-reexports`).

- `ConnectOptions`, `DistBlockingError`, `DistConnection` (from
  `erly-erldist-blocking`) -- `DistBlockingError` is the `Connect` error
  payload; `DistConnection` is what the client's own generic parameter
  defaults to; the rest is the connection vocabulary `connect` takes.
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

- **Sans-io codec.** Encoders, decoders, typed shapes, and the codec
  error type all live in `erly-net-kernel`. Adding any of those here
  would re-introduce the conflation ADR 0017 split apart.
- **Wire-format hardening / DoS resistance.** Per the trust model: this
  crate trusts its peer is cookie-authenticated. Adversarial-input
  handling is not a goal.
- **Subscription / monitoring.** `monitor_nodes/1,2` push events require
  a different abstraction (event loop or async receive). Out of domain
  for this synchronous RPC wrapper.
- **Tokio runtime -- handled by the sibling crate `erly-net-kernel-tokio`
  (shipped, Status: ready) per ADR 0028. This crate is blocking-only.**

### Deferred (with engineering reason)

- **Mutation BIFs the codec defers.** `connect_node/1`, `disconnect/1`,
  `start/1,2`, `stop/0` are deferred in the codec
  (`erly-net-kernel`) with concrete engineering blockers (needs-second-
  node topology for `connect_node`/`disconnect`, self-defeating-over-dist
  / trivial-error-only oracle for `start`/`stop`). See that crate's
  Deferred section for the full reasoning. This wrapper inherits the
  deferral; a corresponding blocking method lands here when the codec
  ships the BIF.
- **`setopts` real-OTP coverage.** The `setopts` method is **shipped**
  (encode + decode + mock-adapter reply-unwrapping tests), but its
  realotp / oracle coverage is deferred on the 2-node-dist blocker: a
  faithful probe needs a second connected peer (target `new` persists into
  kernel config; a named-node target mutates the socket carrying the RPC
  reply). Same blocker class as `connect_node` / `disconnect`. See the
  codec's Test strategy for detail.
- **`nodes_info/0` blocking method.** Inherits the codec's deferral:
  the codec cannot decode the opaque `#net_address{}` record without
  committed fixtures from a peer whose address shape has been
  observed (see `erly-net-kernel`'s Deferred section). A
  corresponding blocking method lands here when the codec ships
  `nodes_info`.

## Definition of done for v0.1

- The single-node-oracle-able methods (`nodename`, `get_state`,
  `get_net_ticktime`, `allowed`, `dflag_unicode_io`, `set_net_ticktime`,
  `allow`) work end-to-end against a real OTP node (realotp integration
  test). `set_net_ticktime` and `allow` use the safe, non-disruptive
  round trips documented in the codec's Notes section (increase-only
  ticktime; empty-list allow). `setopts` is covered by mock-adapter
  reply-unwrapping tests only; its realotp coverage is deferred on the
  2-node-dist blocker (see Deferred).
- Mock-adapter lifecycle tests confirm: reentrant in sequence, no extra
  envelopes on drop, connection remains usable after a BadRpc decode-path
  error for every method, `MockAdapter::dropping_after_send` surfaces as
  `NodeDown` (the `Status::Unknown -> NodeDown` routing path is exercised).
- Reply-unwrapping tests cover the happy and malformed paths for each
  BIF, including `setopts` (`Ok` / `Error(noconnection)` / `Ignored` /
  `UnexpectedReply`) and `dflag_unicode_io` (`true` / `false` /
  `UnexpectedReply`).
- `From<NetKernelError>` flattens each codec variant into the matching
  live variant.
- All five workspace gates green.
- Scope-doc Status = `ready`, table row + ADR 0017 reference in
  `02-roadmap.md`.

## Trust model

Inherits from `erly-erldist-blocking`'s peer model: the peer has
presented a valid cookie at handshake time. Same posture as the rest of
the live-node live family.

## Performance budget

Per-call overhead dominated by the underlying RPC round trip
(sub-millisecond on loopback, tens of milliseconds on a typical LAN).
Crate-local work -- envelope construction (sans-io sibling) + decode
(sans-io sibling) + drive loop (this crate) -- is microseconds.
Benchmarks not earned (deferred-with-trigger per ADR 0015).

## Test strategy

- **Mock-adapter unit / lifecycle tests** (`tests/lifecycle.rs`,
  `tests/reply_unwrapping.rs`): drive each blocking method through
  `erly_otp_harness::mock::MockAdapter` with canned replies; assert
  lifecycle invariants, reply-shape envelopes, and BadRpc recovery for
  each method. Pure decoder edge-cases live next to the codec in
  `erly-net-kernel::tests::decoding`; this crate covers the
  live-driven surface.
- **Real-OTP integration test** (`tests/realotp.rs`): self-skips when
  the OTP toolchain is absent (via `OtpFixture::start` returning `None
  => return`); runs by default when the toolchain is present. Exercises
  the single-node-oracle-able BIFs end-to-end against an ephemeral
  `erl` node from `erly-otp-harness::OtpFixture` (`setopts` is excluded --
  see Deferred). Assertions:
  - `nodename()` matches the fixture peer node name.
  - `get_state()` returns `started = Static` (fixture uses `-sname`,
    so the `net_sup` supervisor path fires -- `net_kernel.erl`
    lines 1323-1325).
  - `get_net_ticktime()` returns `Seconds(n)` with `n > 0`.
  - `allowed()` returns `Open` or `Restricted` (not `Ignored`,
    since distribution is running on the fixture node).
  - `set_net_ticktime()` round-trips `Unchanged` (the current value,
    from the preceding `get_net_ticktime()` reading) then
    `ChangeInitiated` (a strictly higher value). Never decreases the
    fixture's tick time.
  - `allow(vec![])` returns `Allowed` via the documented empty-list
    no-op form; does not permanently restrict the fixture's allow-list.
  Per ADR 0016 (adapter-crate oracle carve-out), no separate oracle
  file; the wire-format oracle lives in `erly-net-kernel` and `erly-etf`.

## Runtime stance

`Send + Sync` (all fields are `Send + Sync`; no interior
mutability). All BIF methods take `&mut self`, so shared access
across threads requires wrapping in `Arc<Mutex<NetKernelClient>>` --
but moving a `NetKernelClient` to another thread is safe. Matches the
rest of the live-node live family.

## Open questions

1. **Connection re-use across multiple `XLive` families.** A tool
   builder driving cluster-style queries across multiple BIF families
   currently builds one `XLive` per family. A shared-connection
   abstraction earns its place when a caller surfaces multi-wrapper
   composition; not earned at v0.1.

## Notes on design choices

- **Connection-owning, not borrowing.** Same call as the rest of the
  live-node live family. v0.1 keeps the connection-owning shape for
  symmetry.
- **Error wrapping over flattening.** `NetKernelClientError` has its own
  variants (`UnexpectedReply`, `MissingStateKey`, `DecodeState`) that
  mirror the codec's `NetKernelError` rather than carrying a
  `Codec(NetKernelError)` wrapper. `From<NetKernelError>` flattens at
  the boundary so call sites use `?` naturally.
- **realotp test uses a fixture `-sname` node.** The OTP harness starts
  a short-named ephemeral node, so `get_state` will reliably return
  `started = Static`. This is the most common production shape and avoids
  the need to configure a dynamic-name node for the test.

## Cross-references

Foundation primitives this live crate composes with:

- **Adapter trait.** Canonical at `erly-erldist` (sans-io tier, next to
  `DistMessage` / `DistEvent`); concrete impls in
  `erly-erldist-blocking::DistConnection` (plaintext) and
  `erly-erldist-tls-blocking::TlsDistConnection` (TLS). `NetKernelClient`
  is generic over the trait, so either transport works without code
  change at the call site.
- **Multi-peer.** Drive multiple `NetKernelClient` instances from a
  `erly-dist-pool-blocking::Pool` for cluster-wide `nodename` / `get_state` /
  `get_net_ticktime` queries. Each peer gets its own live wrapper
  sharing the pool's connection lifecycle.
- **Discovery.** `erly-cluster-strategy` + `erly-cluster-fanout` for
  the fan-out pattern when a tool wants "ask every peer at once" rather
  than sequential per-peer driving.
- **Connection health.** `DistConnection::health_check` and
  `DistConnection::stats` (`DistConnectionStats`) for observability
  around long-running monitoring sessions; `lifecycle_events()` returns
  a `DistConnectionEvent` stream for reacting to disconnect / reconnect
  in supervisor-style callers.
- **Backpressure.** `DistConnection::send_blocking` for OTP-faithful
  sender suspension when the dist port is busy. The non-blocking `send`
  returning `WriteBufferFull` is the right call for event-loop
  callers that prefer to surface backpressure to the application.

This crate installs no peer-side state, so the `erly-anchor`
cleanup-on-disconnect pattern is not relevant here.
